# Main host checks, 2026-11-28

Baseline `04f82af2fb973ecdb49b896281fb30909410662c` on `origin/main`.
The second inventory ran at `11198c4817ccd9f87b7ac85cc3e37fada84cc5c4`.
The scoped host fixture follow-up ran at `34da7d97294f731a9043461bcbe0ac4b7f9afb11`.
The kernel build matrix and host checks selected for their filesystem dependencies reran after merging the BreenFS lock-order changes at `e0763e2f95183dd2f23c77f94485b4b8e642f776`.
The later merge of the paired-runtime-key changes touched the paired install harness at `1e58c78545bd7fc1ae44ba07d78a757729840896`. `cargo test --manifest-path tests/persistent_install/Cargo.toml` exited 0.
The later fill-interface merge reran the kernel matrix and host checks that use the changed paths at `136dd4b77c911639a59eae00c5089025ea9c017d`.
The final results combine the second inventory with scoped runs for affected code and recovered local prerequisites.
The inventory commit records these results.

Commands ran on an Apple Silicon macOS host with the repository’s pinned Rust nightly.
The counts use one invocation per file, crate or build profile. A command that exits
nonzero counts once even if it reports multiple failed cases or compiler errors.
Complete logs and exit codes are in `target/host-checks-inventory` in the worktree. Where a diagnostic prints its whole input source, the inventory keeps the error and elides the echoed input.

## Counts

| Group | Baseline run | Baseline failed | Final run | Final failed |
| --- | ---: | ---: | ---: | ---: |
| Python scripts | 773 | 226 | 770 | 216 |
| Python host harnesses | 45 | 15 | 45 | 14 |
| Rust integration targets | 431 | 82 | 431 | 71 |
| Host-test crates | 28 | 10 | 28 | 3 |
| x86-64 kernel builds | 20 | 10 | 20 | 0 |
| ARM64 kernel builds with LLVM | 16 | 1 | 16 | 1 |
| ARM64 kernel build with BAS | 1 | 1 | 1 | 0 |
| **Total** | **1314** | **345** | **1311** | **305** |

## Scope and prerequisites

- Python checks use their executable entry point, unittest discovery, or pytest for test functions without an executable entry point.
- Rust files use `cargo test --test <stem>`. Some of those files are fragments for generated harnesses. Their direct Cargo diagnostics are retained below and the Python wrappers have their own results.
- Host crates use `cargo test --manifest-path tools/<name>-host-tests/Cargo.toml`. The test crate controls any opt-in long cases.
- Kernel profile logs show the feature arguments. The x86 UEFI launcher’s nested Cargo install stalled with an isolated target directory. The direct builds use the launcher’s kernel artifact target from `.cargo/config.toml`.
- The supplemental matrix covers the named filesystem fault-disarm profiles and the ARM64 diagnostic, watchdog and reboot profiles. Its baseline builds use an archive of this repository’s original baseline in the evidence directory. Arbitrary user-supplied feature lists are outside the enumerated matrix.
- ARM64 boot-test builds require `simple_exit.elf` and `hello_time.elf`. The initial clean checkout lacked them. They were built from this checkout with the pinned Breenix Rust library and the in-tree libc, then staged before the ARM64 build checks were repeated.
- The ARM64 compiler reports its existing future-incompatibility advisory for the pinned Rust `core` package.
- The two-root Mac self-host build replay used the pinned compiler, Cargo and fixture inputs for each architecture. The seven recorded binaries and archives matched across the two build roots for each architecture. Both receipt verifier invocations with the recorded paths passed. The no-argument receipt invocations remain visible for comparison.
- The LLVM tool retries ran with `/opt/homebrew/opt/llvm/bin` on `PATH`.
- The OOM inventory check reran on the corrected ownership rows after each filesystem merge. The other kmem-host-tests targets ran at their respective merge commits.
- The clean-room rule excluded two BusyBox source harnesses. Three GL QEMU checks could not finish on the baseline because their external build inputs were absent. They were held out of the second inventory because they require the copyleft emulator build tree. `gt710_synthetic.py` and `vigil_record_fixture.py` are fixture helpers.
- The bare `boot_tests,coreproof` combination has no selected component. It is included as a diagnostic row. The matrix verifies 3 of 3 component profiles used by the gate script (A, C and H).
- Eleven Python checks first failed to locate in-tree modules. Their counted result uses the same command with the repository root, `tests`, `scripts` and `scripts/metal` on `PYTHONPATH`.
- These counts include missing artifacts, unsupported direct Cargo fixture invocations and the bare Coreproof diagnostic.
- Guest boots and live metal access were outside this host inventory.

1311 commands have before and after runs. Nonzero exits among them went from 342 to 305.

## Kernel build profiles

| Architecture | Features | Baseline exit | Final exit |
| --- | --- | ---: | ---: |
| ARM64 kernel builds with LLVM | `arm_a_609` | 0 | 0 |
| ARM64 kernel builds with LLVM | `boot_tests` | 0 | 0 |
| ARM64 kernel builds with LLVM | `boot_tests,coreproof` | 101 | 101 |
| ARM64 kernel builds with LLVM | `boot_tests,coreproof,coreproof_component_a` | 0 | 0 |
| ARM64 kernel builds with LLVM | `boot_tests,coreproof,coreproof_component_c` | 0 | 0 |
| ARM64 kernel builds with LLVM | `boot_tests,coreproof,coreproof_component_h` | 0 | 0 |
| ARM64 kernel builds with LLVM | `boot_tests,ext2_lock_race` | 0 | 0 |
| ARM64 kernel builds with LLVM | `boot_tests,fs_fault_inject` | 0 | 0 |
| ARM64 kernel builds with LLVM | `boot_tests,fs_fault_inject,fs_fault_disarm_corrupt_inode` | 0 | 0 |
| ARM64 kernel builds with LLVM | `boot_tests,fs_fault_inject,fs_fault_disarm_eio` | 0 | 0 |
| ARM64 kernel builds with LLVM | `boot_tests,fs_fault_inject,fs_fault_disarm_short_read` | 0 | 0 |
| ARM64 kernel builds with LLVM | `breenfs_commit_window,breenfs_corrupt_inject` | 0 | 0 |
| ARM64 kernel builds with LLVM | `production` | 0 | 0 |
| ARM64 kernel builds with LLVM | `server_reboot_fault` | 0 | 0 |
| ARM64 kernel builds with LLVM | `testing` | 0 | 0 |
| ARM64 kernel builds with LLVM | `watchdog_fault_inject` | 0 | 0 |
| ARM64 kernel build with BAS | `production` | 101 | 0 |
| x86-64 kernel builds | `blocking_recv_test` | 0 | 0 |
| x86-64 kernel builds | `boot_tests` | 101 | 0 |
| x86-64 kernel builds | `boot_tests,ext2_lock_race` | 101 | 0 |
| x86-64 kernel builds | `boot_tests,ext2_lock_race,testing,external_test_bins` | 101 | 0 |
| x86-64 kernel builds | `boot_tests,fs_fault_inject` | 101 | 0 |
| x86-64 kernel builds | `boot_tests,fs_fault_inject,fs_fault_disarm_corrupt_inode,testing,external_test_bins` | 101 | 0 |
| x86-64 kernel builds | `boot_tests,fs_fault_inject,fs_fault_disarm_eio,testing,external_test_bins` | 101 | 0 |
| x86-64 kernel builds | `boot_tests,fs_fault_inject,fs_fault_disarm_short_read,testing,external_test_bins` | 101 | 0 |
| x86-64 kernel builds | `boot_tests,fs_fault_inject,testing,external_test_bins` | 101 | 0 |
| x86-64 kernel builds | `boot_tests,testing,external_test_bins` | 101 | 0 |
| x86-64 kernel builds | `dns_test_only` | 0 | 0 |
| x86-64 kernel builds | `interactive` | 0 | 0 |
| x86-64 kernel builds | `kthread_test_only` | 0 | 0 |
| x86-64 kernel builds | `nonblock_eagain_test` | 0 | 0 |
| x86-64 kernel builds | `production` | 0 | 0 |
| x86-64 kernel builds | `testing` | 0 | 0 |
| x86-64 kernel builds | `testing,boot_tests,x86_staged_registry,btrt` | 101 | 0 |
| x86-64 kernel builds | `testing,btrt` | 0 | 0 |
| x86-64 kernel builds | `testing,external_test_bins` | 0 | 0 |
| x86-64 kernel builds | `workqueue_test_only` | 0 | 0 |

## Python scripts failures on main

```text
$ python3 tests/a3_qemu_blob_cache_test.py
/var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/a3-host-cache-dta5or1j/cache.c:6:10: fatal error: 'epoxy/egl.h' file not found
Exit 1 → pending

$ python3 tests/a3_qemu_egl_init_test.py
FileNotFoundError: [Errno 2] No such file or directory: '/tmp/breenix-qemu-gl-build/src/qemu-10.0.12-utm/build-breenix/qapi/qapi-types-ui.h'
Exit 1 → pending

$ python3 tests/a3_qemu_renderer_test.py
FileNotFoundError: [Errno 2] No such file or directory: '/tmp/breenix-qemu-gl-build/src/qemu-10.0.12-utm/hw/display/virtio-gpu-virgl.c'
Exit 1 → pending

$ python3 tests/ahci_completion_timeout_test.py
error[E0609]: no field `wait_by` on type `&CmdToken`
Exit 1 → 1

$ python3 tests/arm64_image_layout_test.py
ValueError: cannot find NC_DMA_SIZE
Exit 1 → 0

$ python3 tests/arm_boot_hygiene_test.py
error[E0425]: cannot find function `reconcile_machine_state` in this scope
Exit 101 → 0

$ python3 tests/bld_allocation_budget.py
usage: bld_allocation_budget.py [-h] objects archive
Exit 2 → 2

$ python3 tests/boot_artifacts_test.py
AssertionError: Items in the first set but not the second:
Exit 1 → 0

$ python3 tests/boot_interactive_qmp_test.py
AssertionError: True is not false : a one-case run must not register with Vigil
Exit 1 → 1

$ python3 tests/boot_progress_test.py
AssertionError: True is not false
Exit 1 → 1

$ python3 tests/breenfs_commit_preemption_test.py
AssertionError: 'preemption_point();' not found in '{\n        self.publishable()?;\n        let result = self.settle_changes();\n        self.result(result)?;\n        #[cfg(test)]\n        self.check_space_state();\n        Ok(self.space_root)\n    }'
Exit 1 → 1

$ python3 tests/breenfs_corrupt_fixture_test.py
AssertionError: 117.01382033294067 not less than 60
Exit 1 → 0

$ python3 tests/breenfs_orphan_observation_test.py
AssertionError: '16' not found in 'filesystem needs exactly one valid ROOT record'
Exit 1 → 1

$ python3 tests/breenfs_scrub_abi_test.py
ValueError: substring not found
Exit 1 → 0

$ python3 tests/breenfs_wait_retry_test.py
error[E0432]: unresolved import `super::cache::PressureWait`
Exit 1 → 1

$ python3 tests/breengel_console_observation_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/breengel_inflight_screen_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/breengel_runtime_display_test.py
TypeError: cannot unpack non-iterable int object
Exit 1 → 1

$ python3 tests/breengel_scale2_ownership_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/breengel_x86_image_test.py
EE.
Exit 1 → 1

$ python3 tests/bterm_acceptance_paths_test.py
error[E0433]: failed to resolve: could not find `input` in the crate root
Exit 1 → 0

$ python3 tests/bwm_check_storage_test.py
AssertionError: 1 != 0 : error[E0609]: no field `costs` on type `CheckWorkspace`
Exit 1 → 1

$ python3 tests/bwm_completed_frame_timing_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libuitest`
Exit 1 → 1

$ python3 tests/bwm_hold_deadline_test.py
AssertionError: 'wake::wait_ns(timeout, pacing_ns(), hold)' not found in (echoed source omitted)
Exit 1 → 1

$ python3 tests/bwm_input_buffer_test.py
error[E0610]: `u64` is a primitive type and therefore doesn't have fields
Exit 1 → 1

$ python3 tests/bwm_memory_bound_test.py
error[E0433]: cannot find module or crate `libuitest` in this scope
Exit 1 → 1

$ python3 tests/bwm_prompt_report_test.py
AssertionError: 101 != 0 : error[E0425]: cannot find function `poll` in module `io`
Exit 1 → 1

$ python3 tests/bwm_startup_failure_test.py
AssertionError: True is not false
Exit 1 → 1

$ python3 tests/canvas_wait_test.py
error[E0433]: failed to resolve: could not find `park` in `task`
Exit 1 → 1

$ python3 tests/cargo_image_stage_test.py
FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/kd/aarch64/ld-breenix.so'
Exit 1 → 1

$ python3 tests/cargo_port_test.py
FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
Exit 1 → 1

$ python3 tests/cargo_suite_test.py
AssertionError: '4af0de1d89b99abdf23e4164ee821af89e2b12ebd13b630eb27e05d37c14b6c9' != 'd2e8fbde0080ee2ced108abb5175f2d1dd8afc732ed2a1fbafba477835da0b86'
Exit 1 → 1

$ python3 tests/console_gpu_admission_test.py
AssertionError: 'screen::await_binding()' not found in 'fn read_back(tgid: u64, a: &mut abi::Readback, observer: Observer, arg: Option<u64>) -> Result<u64, Refused> {\n    read_back_impl(tgid, a, observer, arg, None)\n}'
Exit 1 → 1

$ python3 tests/console_gpu_owner_path_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/cxx_runtime_probe_test.py
AssertionError: False is not true : run scripts/create_ext2_disk.sh --arch aarch64 first
Exit 1 → 1

$ python3 tests/cxx_runtime_test.py
fatal: cannot change to '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/rust-fork': No such file or directory
Exit 1 → 1

$ python3 tests/demo_attach_probe_test.py
ValueError: max() iterable argument is empty
Exit 1 → 1

$ python3 tests/demo_review_test.py
ValueError: max() iterable argument is empty
Exit 1 → 1

$ python3 tests/demos_resize_geometry_test.py
AssertionError: 1 != 0 : error[E0428]: the name `Frame` is defined multiple times
Exit 1 → 1

$ python3 tests/desktop_gpu_admission_test.py
error[E0433]: failed to resolve: could not find `window` in `libbreenix`
Exit 1 → 1

$ python3 tests/display_consumer_admission_test.py
AssertionError: 1 != 0 : error[E0599]: no method named `current_mode` found for struct `Modes` in the current scope
Exit 1 → 1

$ python3 tests/e6_abi_test.py
usage: e6_abi_test.py [-h] [--legacy] [root]
Exit 2 → 2

$ python3 tests/e6_runtime_test.py
usage: e6_runtime_test.py [-h] [--headers-only | --thread-stack-only]
Exit 2 → 2

$ python3 tests/effort_target_guard_test.py
AssertionError: False is not true : Missing breenix-runs; run scripts/build-host-test-tools.sh from the repository root
Exit 1 → 0

$ python3 tests/ext2_create_io_test.py
AssertionError: error[E0432]: unresolved import `crate::block::BlockDevice`
Exit 1 → 1

$ python3 tests/ext2_mount_data_io_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/ext2_orphan_bitmap_test.py
error[E0599]: no method named `remount_read_only` found for struct `ext2::mount_device::MountDevice` in the current scope
Exit 1 → 1

$ python3 tests/ext2_removal_pressure_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/ext2_sparse_extension_test.py
AssertionError: error[E0425]: cannot find function `zero_file_tail` in this scope
Exit 1 → 1

$ python3 tests/gen_stage_boot_markers_test.py
AssertionError: 1 != 0 : userspace/programs/src/suite_breengel/stage_boot_markers.in is missing or stale: run scripts/gen-stage-boot-markers.py
Exit 1 → 1

$ python3 tests/gpu_batch_wait_test.py
error[E0609]: no field `warm_required` on type `&Ctx`
Exit 1 → 1

$ python3 tests/gpu_expect_test.py
AssertionError: Regex didn't match: '[A-Za-z][A-Za-z -]* \\(#[0-9A-Fa-f]{6}\\)' not found in 'Fixed stage renderer: breengel, target "fixed inputs", one passed composition/takeover-giveback tile, key 20 ms, elapsed 250 ms, fps 60, no thumbnails or spotlight; boundary from the scanout record.'
Exit 1 → 1

$ python3 tests/gpu_large_target_view_test.py
error[E0609]: no field `extra_modes` on type `Modes`
Exit 1 → 1

$ python3 tests/gpu_test_control_reset_test.py
error[E0425]: cannot find function `arch_without_interrupts` in the crate root
Exit 1 → 1

$ python3 tests/gt710_alpha_report_test.py
ValueError: missing checkpoint isolation/client-cannot-scanout end
Exit 1 → 1

$ python3 tests/gt710_artifact_memory_test.py
error[E0425]: cannot find value `resource_row` in this scope
Exit 1 → 1

$ python3 tests/gt710_bar_flush_test.py
error[E0599]: no method named `live` found for mutable reference `&mut impl Io` in the current scope
Exit 1 → 1

$ python3 tests/gt710_batch_progress_test.py
AssertionError: 1 != 0 : error[E0609]: no field `warm_required` on type `&&Context`
Exit 1 → 1

$ python3 tests/gt710_bench_test.py
error: function `run_c5e` is never used
Exit 1 → 1

$ python3 tests/gt710_breengel_evidence_test.py
AssertionError: 'FAIL' != 'PASS'
Exit 1 → 1

$ python3 tests/gt710_breengel_full_test.py
ValueError: missing checkpoint composition/backend-error end
Exit 1 → 1

$ python3 tests/gt710_breengel_selection_test.py
ValueError: missing checkpoint composition/backend-error end
Exit 1 → 1

$ python3 tests/gt710_c1_test.py
error[E0425]: cannot find function `run_c6` in module `probe_gpu_bench`
Exit 1 → 1

$ python3 tests/gt710_ce_pause_test.py
error[E0433]: failed to resolve: could not find `park` in `task`
Exit 1 → 1

$ python3 tests/gt710_ce_transfers_test.py
IndexError: list index out of range
Exit 1 → 1

$ python3 tests/gt710_clock_report_test.py
ValueError: missing checkpoint isolation/client-cannot-scanout end
Exit 1 → 1

$ python3 tests/gt710_clock_test.py
error: function `probe_reader` is never used
Exit 1 → 1

$ python3 tests/gt710_cold_selection_test.py
AssertionError: 1 != 0
Exit 1 → 1

$ python3 tests/gt710_completion_milestone_test.py
ValueError: console and GPU suites require production build.profile
Exit 1 → 1

$ python3 tests/gt710_console_backing_test.py
error[E0599]: no method named `identify` found for struct `Arc<Pages>` in the current scope
Exit 1 → 1

$ python3 tests/gt710_console_input_diagnostics_test.py
AssertionError: 101 != 0 :
Exit 1 → 1

$ python3 tests/gt710_console_trace_lock_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `window` in the crate root
Exit 1 → 1

$ python3 tests/gt710_content_receipt_test.py
AssertionError: 1 != 0 : error[E0061]: this function takes 2 arguments but 3 arguments were supplied
Exit 1 → 1

$ python3 tests/gt710_contexts_orchestration_test.py
error[E0425]: cannot find function `checked_traps` in this scope
Exit 1 → 1

$ python3 tests/gt710_core_adapter_test.py
error[E0599]: no method named `present_complete` found for struct `NativeChannel` in the current scope
Exit 1 → 1

$ python3 tests/gt710_core_ownership_test.py
error[E0433]: failed to resolve: could not find `console` in the crate root
Exit 1 → 1

$ python3 tests/gt710_coverage_cost_test.py
KeyError: 'values'
Exit 1 → 1

$ python3 tests/gt710_crc_ordering_test.py
AssertionError: 1 != 0 : error[E0425]: cannot find function `restore_accepted` in module `native`
Exit 1 → 1

$ python3 tests/gt710_display_evidence_test.py
error[E0425]: cannot find function `restore_accepted` in module `native`
Exit 1 → 1

$ python3 tests/gt710_display_restore_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/gt710_draw_submission_test.py
error[E0308]: mismatched types
Exit 1 → 1

$ python3 tests/gt710_fifo_present_test.py
AssertionError: 'Transition::for_mutation(tgid)?' not found in (echoed source omitted)
Exit 1 → 1

$ python3 tests/gt710_frame_retirement_test.py
error[E0063]: missing field `draw_groups` in initializer of `NativeChannel`
Exit 1 → 1

$ python3 tests/gt710_gr_two_channel_test.py
error[E0433]: failed to resolve: could not find `gk208` in the crate root
Exit 1 → 1

$ python3 tests/gt710_icons_admission_test.py
error[E0433]: failed to resolve: unresolved import
Exit 1 → 1

$ python3 tests/gt710_isolation_report_test.py
ValueError: missing checkpoint isolation/client-cannot-scanout end
Exit 1 → 1

$ python3 tests/gt710_latched_observation_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/gt710_logical_mode_path_test.py
error[E0433]: failed to resolve: could not find `serial_println` in the crate root
Exit 1 → 1

$ python3 tests/gt710_native_console_record_test.py
thread 'main' panicked at /var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/tmp980lj39c/console.rs:48:2: assertion `left == right` failed
Exit 1 → 1

$ python3 tests/gt710_native_install_test.py
error[E0432]: unresolved import `crate::gpu::dev::Device`
Exit 1 → 1

$ python3 tests/gt710_native_update_test.py
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `gpu_abi`
Exit 1 → 1

$ python3 tests/gt710_observation_path_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/gt710_output_perturb_test.py
error[E0425]: cannot find value `RESIDENT_CENSUS` in module `tc_op`
Exit 1 → 1

$ python3 tests/gt710_owner_mode_restore_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/gt710_panic_capture_identity_test.py
fatal: Not a valid commit name bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
Exit 1 → 1

$ python3 tests/gt710_panic_route_test.py
.fatal: Not a valid commit name bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
Exit 1 → 1

$ python3 tests/gt710_panic_userd_test.py
error: couldn't read `/var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/tmpgizh52sx/@ROOT@/kernel/src/gpu/gk208/edid.rs`: No such file or directory (os error 2)
Exit 1 → 1

$ python3 tests/gt710_performance_report_test.py
ValueError: missing checkpoint isolation/client-cannot-scanout end
Exit 1 → 1

$ python3 tests/gt710_preemption_test.py
error[E0433]: failed to resolve: could not find `gpu` in the crate root
Exit 1 → 1

$ python3 tests/gt710_present_acceptance_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/gt710_present_miss_trace_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `window` in the crate root
Exit 1 → 1

$ python3 tests/gt710_present_retirement_test.py
error[E0609]: no field `modes` on type `Display`
Exit 1 → 1

$ python3 tests/gt710_present_test.py
AssertionError: '(0..1 + READBACK_BYTES / 4096).map(|i| dma.address(i))' not found in (echoed source omitted)
Exit 1 → 1

$ python3 tests/gt710_presentation_selection_test.py
ValueError: missing checkpoint isolation/client-cannot-scanout end
Exit 1 → 1

$ python3 tests/gt710_probe_console_test.py
error[E0425]: cannot find value `display_modes` in this scope
Exit 1 → 1

$ python3 tests/gt710_probe_routes_test.py
AssertionError: Items in the first set but not the second:
Exit 1 → 1

$ python3 tests/gt710_probe_startup_test.py
IndexError: list index out of range
Exit 1 → 1

$ python3 tests/gt710_probe_window_test.py
IndexError: list index out of range
Exit 1 → 1

$ python3 tests/gt710_profile_test.py
AttributeError: 'Driver' object has no attribute 'migration_phase'
Exit 1 → 1

$ python3 tests/gt710_quad_coordinates_test.py
thread 'main' panicked at /var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/tmpwae1gmnz/encode.rs:1865:3: assertion `left == right` failed: convert each distinct rectangle coordinate once
Exit 1 → 1

$ python3 tests/gt710_raster_phase_test.py
AssertionError: 1 != 0 : error[E0061]: this function takes 2 arguments but 3 arguments were supplied
Exit 1 → 1

$ python3 tests/gt710_readback_aperture_test.py
AssertionError: 'console.width' not found in (echoed source omitted)
Exit 1 → 1

$ python3 tests/gt710_readback_fence_wait_test.py
error[E0433]: failed to resolve: unresolved import
Exit 1 → 1

$ python3 tests/gt710_request_batch_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/gt710_reset_mode_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/gt710_reset_retirement_test.py
error[E0609]: no field `cpu_reading` on type `&Resource`
Exit 1 → 1

$ python3 tests/gt710_resources_report_test.py
ValueError: missing checkpoint isolation/client-cannot-scanout end
Exit 1 → 1

$ python3 tests/gt710_restart_state_test.py
error[E0560]: struct `Monitor<'_>` has no field named `resident_polls`
Exit 1 → 1

$ python3 tests/gt710_retained_acceptance_test.py
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `gpu_abi`
Exit 1 → 1

$ python3 tests/gt710_retained_verdict_test.py
AssertionError: 1 != 0
Exit 1 → 1

$ python3 tests/gt710_runner_restore_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/gt710_runtime_upload_test.py
error[E0425]: cannot find function `upload_slot_with` in module `gt710_artifacts`
Exit 1 → 1

$ python3 tests/gt710_scanout_extent_test.py
error[E0061]: this function takes 4 arguments but 3 arguments were supplied
Exit 1 → 1

$ python3 tests/gt710_session_present_failure_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: use of unresolved module or unlinked crate `gpu_abi`
Exit 1 → 1

$ python3 tests/gt710_shapes_report_test.py
ValueError: missing checkpoint isolation/client-cannot-scanout end
Exit 1 → 1

$ python3 tests/gt710_source_alias_test.py
error[E0425]: cannot find value `phase` in this scope
Exit 1 → 1

$ python3 tests/gt710_stage_proc_test.py
error[E0425]: cannot find function `get_monotonic_time_ns` in module `crate::time`
Exit 1 → 1

$ python3 tests/gt710_stall_snapshot_test.py
error[E0308]: mismatched types
Exit 1 → 1

$ python3 tests/gt710_stream_overflow_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/gt710_submitted_receipt_test.py
AssertionError: 1 != 0 : error[E0061]: this function takes 2 arguments but 3 arguments were supplied
Exit 1 → 1

$ python3 tests/gt710_trap_ack_capture_test.py
error[E0308]: mismatched types
Exit 1 → 1

$ python3 tests/gt710_two_boot_acceptance_test.py
ValueError: core producer capture incomplete, dirty, gapped or wrong commit
Exit 1 → 1

$ python3 tests/gt710_ui_step_test.py
TypeError: UiStep.test_launch_shape_completion_marker.<locals>.<lambda>() got an unexpected keyword argument 'only'
Exit 1 → 1

$ python3 tests/gt710_upload_cost_test.py
error[E0609]: no field `cpu_reading` on type `&mut Resource`
Exit 1 → 1

$ python3 tests/gt710_upload_lifetime_test.py
error[E0609]: no field `categories` on type `Suite`
Exit 1 → 1

$ python3 tests/gt710_vbios_perf_test.py
error: aborting due to 1 previous error
Exit 1 → 1

$ python3 tests/gt710_window_front_test.py
error[E0433]: failed to resolve: could not find `pipeline` in `super`
Exit 1 → 1

$ python3 tests/gt710_window_lifetime_test.py
error[E0433]: failed to resolve: could not find `pipeline` in `super`
Exit 1 → 1

$ python3 tests/gt710_wm_fence_wait_test.py
AssertionError: 'let id = wait_for_completion(None, true, false,' not found in (echoed source omitted)
Exit 1 → 1

$ python3 tests/gt710_wm_step_test.py
AssertionError: 0 != 1
Exit 1 → 1

$ python3 tests/gt710_worker_fence_wait_test.py
error[E0433]: failed to resolve: could not find `park` in `task`
Exit 1 → 1

$ python3 tests/guskit_picker_render_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: use of unresolved module or unlinked crate `session_dialog`
Exit 1 → 1

$ python3 tests/guskit_session_title_test.py
error[E0425]: cannot find value `resize` in this scope
Exit 1 → 1

$ python3 tests/guskit_sharegone_order_test.py
AssertionError: 1 != 0 : error[E0425]: cannot find function `phase` in this scope
Exit 1 → 1

$ python3 tests/i6300esb_mmio_test.py
/opt/homebrew/opt/llvm/bin/llvm-nm: error: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/target/aarch64-breenix-kernel/release/kernel-aarch64: No such file or directory
Exit 1 → 1

$ python3 tests/init_bsshd_receipt_test.py
ValueError: cutover boot did not supply its verification receipts
Exit 1 → 1

$ python3 tests/input_pressure_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `pipeline` in `window`
Exit 1 → 1

$ python3 tests/input_watermark_order_test.py
error[E0433]: failed to resolve: could not find `clock` in the crate root
Exit 1 → 1

$ python3 tests/k6_link_record_test.py
ValueError: cannot resolve -lc in the linker's -L directories
Exit 1 → 1

$ python3 tests/libc_busybox_install_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/libc_host_test.py
usage: libc_host_test.py [-h] [--llvm-nm LLVM_NM] archive
Exit 2 → 2

$ python3 tests/llvm_port_test.py
FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/llvm-port/x86_64/record.json'
Exit 1 → 1

$ python3 tests/loader_stack_reservation_test.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/metal_breenfs_install_recovery_test.py
TypeError: StoppedUpgradeTest.test_upgrade_replaces_only_the_admitted_next_and_keeps_current_and_rescue.<locals>.<lambda>() got an unexpected keyword argument 'writable_root'
Exit 1 → 1

$ python3 tests/metal_console_test.py
AttributeError: 'Driver' object has no attribute 'migration_phase'
Exit 1 → 1

$ python3 tests/metal_persistent_test.py
FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/.config/breenix-metal/host.env'
Exit 1 → 1

$ python3 tests/metal_prebuilt_test.py
AttributeError: 'types.SimpleNamespace' object has no attribute 'stub'
Exit 1 → 1

$ python3 tests/metal_smb_test.py
AssertionError: 'users-hostssh smb-restart' not found in (echoed source omitted)
Exit 1 → 1

$ python3 tests/metal_tools_test.py
AssertionError: '7d13eeb7f255ef0f301d293a824d4cbcdb6025671a3334db524bd38ae434dd2d' != 'ce78728d038e3e6db31c79155e19454ff403b8e6ff4e1d4976f0c57ffced15e2'
Exit 1 → 1

$ python3 tests/migrate_manifest_test.py
FileNotFoundError: [Errno 2] No such file or directory: PosixPath('/Users/wrb/fun/code/breenix.worktrees/fx/host-green/tools/breenfs/target/debug/breenfs-mkfs')
Exit 1 → 1

$ python3 tests/networking_resolve_image_test.py
AssertionError: 2 != 0 : Creating ext2 disk image...
Exit 1 → 1

$ python3 tests/ns7_acceptance_test.py
error[E0425]: cannot find function `is_member` in module `sequence`
Exit 1 → 1

$ python3 tests/persistent_migrate_test.py
AssertionError: 1052672 not less than 1048578
Exit 1 → 1

$ python3 tests/qemu_desktop_stage_test.py
ModuleNotFoundError: No module named 'vm_site'
Exit 1 → 1

$ python3 tests/qemu_gl_test.py
AssertionError: 1 != 0 : ==> Commit: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa deployed=1
Exit 1 → 1

$ python3 tests/qemu_pci_ecam_test.py
error[E0425]: cannot find function `active_boot_pa_limit` in this scope
Exit 1 → 1

$ python3 tests/remote_upgrade_test.py
AssertionError: False is not true : {'boot': '20261023T000000Z-metal', 'powerOn': 999, 'passed': False, 'sshAttempts': 4, 'error': 'ValueError: OpenSSH failed (exit 127)', 'completedAt': 1000}
Exit 1 → 1

$ python3 tests/rust_host_elf_parity_test.py
FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
Exit 1 → 0

$ python3 tests/rust_host_libc_abi_test.py
usage: rust_host_libc_abi_test.py [-h] [--rustc RUSTC] [--clang CLANG]
Exit 2 → 2

$ python3 tests/rust_host_link_test.py
usage: rust_host_link_test.py [-h] --arch {x86_64,aarch64} [--readelf READELF]
Exit 2 → 2

$ python3 tests/rust_host_probe_test.py
FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
Exit 1 → 1

$ python3 tests/rust_link_image_stage_test.py
FileNotFoundError: [Errno 2] No such file or directory: '/var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/tmpqp_lcruv/toolchain/rust-host/hosted-libc-x86_64.json'
Exit 1 → 1

$ python3 -m unittest discover -s tests -p rust_link_suite_test.py
FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/release/bld'
Exit 1 → 1

$ python3 tests/rustc_port_test.py
AssertionError: 1 != 0 : Traceback (most recent call last):
Exit 1 → 1

$ python3 tests/screen_acceptance_test.py
ValueError: GT 710 PCI function: expected one record, got 0
Exit 1 → 1

$ python3 tests/screen_binding_test.py
error[E0425]: cannot find value `CRC` in this scope
Exit 1 → 1

$ python3 tests/screen_evidence_test.py
error[E0433]: failed to resolve: could not find `CrcRequest` in `screen`
Exit 1 → 1

$ python3 tests/screen_lifecycle_test.py
error: field `perturb_attempted` is never read
Exit 1 → 1

$ python3 tests/screen_perturb_acceptance_test.py
ValueError: missing checkpoint device/no-fallback intent
Exit 1 → 1

$ python3 tests/screen_sor_crc_test.py
ValueError: missing checkpoint isolation/client-cannot-scanout end
Exit 1 → 1

$ python3 tests/selfhost_mac_receipt.py
ValueError: not enough values to unpack (expected 2, got 0)
Exit 1 → 1

$ python3 tests/serial_arm_order_test.py
error[E0433]: failed to resolve: could not find `tracing` in the crate root
Exit 1 → 1

$ python3 tests/serial_tx_drain_test.py
error[E0599]: no function or associated item named `acquire_ordered` found for struct `Ownership` in the current scope
Exit 1 → 1

$ python3 tests/server_target_test.py
ValueError: invalid VM boot identity
Exit 1 → 1

$ python3 tests/smbfsd_idle_memory_test.py
AssertionError: 1 != 0 : error: function `getpid` is never used
Exit 1 → 1

$ python3 tests/stall_launchers_test.py
AssertionError: 1 != 0 : UTC clock PASS source=UEFI guest=1795867259 host=1795867260.047 offset=-1.047s bracket=[1795867258.952,1795867260.047]
Exit 1 → 1

$ python3 tests/suite_outcome_memory_test.py
error[E0609]: no field `gui` on type `Screen`
Exit 1 → 1

$ python3 tests/suite_resume_test.py
PermissionError: [Errno 13] Permission denied: '/var/lib/breenix-metal'
Exit 1 → 1

$ python3 tests/suite_runner_roles_test.py
AssertionError: 'pub [5310 chars]  // The desktop gui-apps subreaper owns the b[13809 chars]   }' != 'pub [5310 chars]  // A full run as PID 1 keeps the memory reco[11370 chars]   }'
Exit 1 → 1

$ python3 tests/suite_verdict_test.py
AssertionError: 1 != 0 : FAIL: SUITE toolchain START cases=70 but the manifest lists 73 cases
Exit 1 → 1

$ python3 tests/toolchain_bundle_test.py
usage: toolchain_bundle_test.py [-h] [--probe PROBE] [--baseline BASELINE]
Exit 2 → 2

$ python3 tests/toolchain_cc_corpus_test.py
AssertionError: 1 != 0 : /Users/wrb/fun/code/breenix.worktrees/fx/host-green/scripts/build-toolchain.sh: line 39: BREENIX_TOOLCHAIN_CLANG: set the pinned absolute Clang path
Exit 1 → 1

$ python3 tests/toolchain_inventory_test.py
FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/debug/bcc'
Exit 1 → 1

$ python3 tests/toolchain_suite_linker_test.py
KeyError: 'TOOLCHAIN_ARM_BUNDLE'
Exit 1 → 1

$ python3 tests/toolchain_sysroot_test.py
usage: toolchain_sysroot_test.py [-h] --clang CLANG --lld LLD --ar AR
Exit 2 → 2

$ python3 tests/ui_app_control_test.py
ValueError: max() iterable argument is empty
Exit 1 → 1

$ python3 tests/ui_bundle_disk_test.py
AssertionError: 1 != 0
Exit 1 → 1

$ python3 tests/ui_case_phases_test.py
AssertionError: error: field `mutations` is never read
Exit 1 → 1

$ python3 tests/ui_config_isolation_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: use of unresolved module or unlinked crate `control`
Exit 1 → 1

$ python3 tests/ui_control_watchdogs_test.py
AssertionError: Items in the first set but not the second:
Exit 1 → 1

$ python3 tests/ui_stored_frames_test.py
error[E0433]: cannot find `control` in `suite`
Exit 101 → 101

$ python3 tests/ui_teardown_trace_test.py
AssertionError: error[E0433]: failed to resolve: unresolved import
Exit 1 → 1

$ python3 tests/uitest_arena_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: use of unresolved module or unlinked crate `breenix_suite`
Exit 1 → 1

$ python3 tests/uitest_capture_busy_test.py
AssertionError: 1 != 0 : error[E0425]: cannot find function `during` in this scope
Exit 1 → 1

$ python3 tests/uitest_collect_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `control` in `suite`
Exit 1 → 1

$ python3 tests/uitest_devices_runtime_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `messages` in the crate root
Exit 1 → 1

$ python3 tests/uitest_fixture_creation_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libbreenix`
Exit 1 → 1

$ python3 tests/uitest_local_collect_test.py
AssertionError: 1 != 0 : error[E0425]: cannot find value `startup_record` in this scope
Exit 1 → 1

$ python3 tests/uitest_ownership_runtime_test.py
AssertionError: 1 != 0 : error[E0425]: cannot find function `outputs` in module `self`
Exit 1 → 1

$ python3 tests/uitest_pin_cache_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libbreenix`
Exit 1 → 1

$ python3 tests/uitest_startup_regression_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `startup` in the crate root
Exit 1 → 1

$ python3 tests/uitest_startup_success_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `process` in `libbreenix`
Exit 1 → 1

$ python3 tests/uitest_startup_trace_test.py
AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `process` in `libbreenix`
Exit 1 → 1

$ python3 tests/userspace_incremental_test.py
AssertionError: 1795867280638016128 != 1795867280522932397
Exit 1 → 1

$ python3 tests/vfs_statfs_fixture_test.py
E
Exit 1 → 1

$ python3 tests/virtio_blk_pci_driver_test.py
error[E0432]: unresolved imports `crate::task::park`, `crate::task::park`
Exit 1 → 1

$ python3 tests/virtio_block_timeout_test.py
error[E0412]: cannot find type `IoContext` in this scope
Exit 1 → 1

$ python3 tests/vm_candidate_test.py
AssertionError: 1 != 0 : Traceback (most recent call last):
Exit 1 → 1

$ python3 tests/vm_clock_verdict_test.py
AssertionError: 'PASS: SUITE time DONE passed=92 failed=0' not found in 'UTC clock FAIL: missing guest UTC epoch record\nFAIL: SUITE time DONE passed=92 failed=0 skipped=0 total=92: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48\n'
Exit 1 → 1

$ python3 tests/vm_suite_disk_test.py
AssertionError: 1 != 0 : FAIL: SUITE disk DONE passed=1 failed=0 skipped=0 total=1: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48
Exit 1 → 1

$ python3 tests/window_claim_end_test.py
error[E0433]: failed to resolve: could not find `events` in the crate root
Exit 1 → 1

$ python3 tests/window_pipeline_tail_test.py
error[E0433]: failed to resolve: unresolved import
Exit 1 → 1

$ python3 tests/wm_elapsed_test.py
AssertionError: 1 != 0 : error[E0425]: cannot find function `hostpointer_acked` in module `breenix_suite::suite`
Exit 1 → 1

$ python3 tests/wm_pointer_removal_test.py
FileNotFoundError: [Errno 2] No such file or directory: '/var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/tmpniqj_8ba/suite-verdict.txt'
Exit 1 → 1

$ python3 tests/x86_console_status_serial_test.py
thread 'main' panicked at /var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/x86-console-status-1jxh9vg1/check.rs:259:2: assertion failed: serial.contains("SUITE console DONE")
Exit 1 → 1

$ python3 tests/x86_qemu_policy_test.py
AssertionError: False is not true : Missing breenix-runs; run scripts/build-host-test-tools.sh from the repository root
Exit 1 → 0

```

### Python scripts with a new failure at final verification

```text
$ python3 tests/guskit_canvas_redraw_test.py
AssertionError: 101 != 0 :     Blocking waiting for file lock on package cache
Exit 1

$ python3 tests/watchdog_worker_test.py
error[E0412]: cannot find type `W` in this scope
Exit 1

```

## Python host harnesses failures on main

```text
$ python3 tests/arm64_boot_disk_selection_test.py
error[E0433]: failed to resolve: could not find `boot` in the crate root
Exit 1 → 0

$ python3 -m pytest -q tests/breenfs_root_image_test.py
E                   FileNotFoundError: [Errno 2] No such file or directory: 'mke2fs'
Exit 1 → 1

$ python3 tests/breenfs_unmount_host.py
AssertionError: existing UFS path changed
Exit 1 → 1

$ python3 tests/console_fs_logging_test.py
AssertionError: path printed as a byte array: "sys_link: failed: {:?}", e
Exit 1 → 1

$ python3 tests/gt710_console_ribbon_test.py
thread 'main' panicked at /var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/tmpfnmvbl0t/test.rs:37:3: assertion `left == right` failed
Exit 1 → 1

$ python3 tests/libc_stdlib_host.py
error[E0432]: unresolved import `crate::lifecycle`
Exit 1 → 1

$ python3 tests/namei_path_host.py
error[E0061]: this function takes 2 arguments but 1 argument was supplied
Exit 1 → 1

$ python3 tests/persistent_namespace_host.py
ValueError: substring not found
Exit 1 → 1

$ python3 tests/screen_supervision_test.py
error[E0412]: cannot find type `AtomicBool` in this scope
Exit 1 → 1

$ python3 tests/stage_boundary_test.py
error[E0425]: cannot find function `readback` in module `win`
Exit 1 → 1

$ python3 tests/ufs_reclaim_host.py
error[E0433]: failed to resolve: could not find `flock` in `fs`
Exit 1 → 1

$ python3 tests/ufs_unmount_host.py
error[E0425]: cannot find value `target` in this scope
Exit 1 → 1

$ python3 tests/ui_canonical_test.py
error: direct cast of function item into an integer
Exit 101 → 101

$ python3 tests/ui_capture_test.py
error[E0432]: unresolved import `breengel::tree`
Exit 101 → 101

$ python3 tests/wm_focus_release_test.py
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `breenix_suite`
Exit 1 → 1

```

## Rust integration targets failures on main

```text
$ cargo test --test atomic_fixed_picture_test
error[E0425]: cannot find value `production_pattern` in this scope
Exit 101 → 101

$ cargo test --test block_request_lifetime_structure
thread 'driver_guard_wedge_call_population_is_pinned' panicked at tests/block_request_lifetime_structure.rs:812:5: assertion `left == right` failed: guard wedge-call census changed across 60 discovered driver Rust files
Exit 101 → 101

$ cargo test --test boot_ribbon_capture_test
error: couldn't read `/Users/wrb/fun/code/breenix.worktrees/fx/host-green/target/debug/build/breenix-a63b2c5dc61c3f4f/out/boot_ribbon.rs`: No such file or directory (os error 2)
Exit 101 → 101

$ cargo test --test boot_target
error[E0004]: non-exhaustive patterns: `Ok(Target::PersistentMigrate)` not covered
Exit 101 → 0

$ cargo test --test breengel_gpu_only
thread 'png_encoder_is_unreachable_from_upload_capable_crates' panicked at tests/breengel_gpu_only.rs:344:9: userspace/programs: PNG encoder reachable through /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/../../libs/libuitest/Cargo.toml
Exit 101 → 101

$ cargo test --test bwm_core_input
error[E0433]: failed to resolve: could not find `render_requirements` in the crate root
Exit 101 → 101

$ cargo test --test bwm_input_backlog_structure
thread 'a_slow_client_receives_discrete_events_in_order_and_motion_keeps_barriers' panicked at tests/bwm_input_backlog_structure.rs:25:9: assertion failed: ops.contains("take_while(|e| w.ring.try_push(*e))")
Exit 101 → 101

$ cargo test --test bwm_launch_points
thread 'launch_point_extends_the_disjoint_point_allocations' panicked at tests/bwm_launch_points.rs:12:5: assertion `left == right` failed
Exit 101 → 101

$ cargo test --test bwm_shutdown
thread 'hotkey_spawn_delivers_term_with_default_action_on_both_spawn_paths' panicked at tests/bwm_shutdown.rs:87:55: called `Option::unwrap()` on a `None` value
Exit 101 → 101

$ cargo test --test bwm_structure
thread 'restricted_grabs_follow_compositor_claims' panicked at tests/bwm_structure.rs:104:42: called `Option::unwrap()` on a `None` value
Exit 101 → 101

$ cargo test --test completion_killable
thread 'killable_wait_checks_fatal_signal_at_each_syscall_wait_boundary' panicked at tests/completion_killable.rs:12:53: called `Option::unwrap()` on a `None` value
Exit 101 → 101

$ cargo test --test completion_killable_runtime
thread 'production_completion_observes_pending_sigkill' panicked at tests/completion_killable_runtime.rs:36:5: error[E0432]: unresolved import `crate::task::park`
Exit 101 → 101

$ cargo test --test console_fixed_picture_test
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `oracle`
Exit 101 → 101

$ cargo test --test console_panel_vt_test
error: expected one of `!` or `::`, found `UPDATE_METHOD`
Exit 101 → 101

$ cargo test --test console_read_structure
thread 'device_modes_poll_and_non_sleeping_device_api' panicked at tests/console_read_structure.rs:71:5: assertion `left == right` failed
Exit 101 → 101

$ cargo test --test console_restore_test
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `raster`
Exit 101 → 101

$ cargo test --test context_restore_structure
thread 'inline_schedule_trampoline_retains_the_redundant_elr_guard' panicked at tests/context_restore_structure.rs:4643:5: assertion `left == right` failed
Exit 101 → 101

$ cargo test --test coreproof_component_h_structure
thread 'inline_schedule_state_is_only_ever_read_via_a_consumed_swap' panicked at tests/coreproof_component_h_structure.rs:33:9: no `.scheduler_ptr` access exists; the census parser has drifted off the source
Exit 101 → 101

$ cargo test --test dhcp_client
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `log`
Exit 101 → 101

$ cargo test --test dispatch_strand_census_behavior
error[E0433]: failed to resolve: unresolved import
Exit 101 → 101

$ cargo test --test dispatch_strand_census_structure
thread 'replacement_census_is_wired_to_save_restore_exit_heartbeat_and_completion' panicked at tests/dispatch_strand_census_structure.rs:275:5: kstrandd is no longer spawned beside kloopbackd
Exit 101 → 0

$ cargo test --test exec_lock_order_structure
thread 'exec_smoke_is_wired_into_both_boot_paths' panicked at tests/exec_lock_order_structure.rs:1848:6: T7 validation: "init main must call run_exec_smoke exactly once per architecture, found 0"
Exit 101 → 101

$ cargo test --test exec_segments
thread 'staged_programs_load_the_same_bytes_as_the_whole_file_copy' panicked at tests/exec_segments.rs:606:33: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/x86_64-breenix/release is missing: build userspace for x86_64 first
Exit 101 → 101

$ cargo test --test fs_backend_boundary_structure
thread 'ext2_references_outside_ext2_stay_under_ceiling' panicked at tests/fs_backend_boundary_structure.rs:208:5: ext2 references outside fs/ext2: 1 lines (ceiling 0)
Exit 101 → 0

$ cargo test --test green_program_envelope_structure
thread 'aarch64_tty_oracle_runs_with_exactly_one_persistent_background_process' panicked at tests/green_program_envelope_structure.rs:215:5: never reached a aarch64-gated call to run_tty_oracle(); main()'s call sequence changed shape enough that this census can no longer find its own stop marker
Exit 101 → 101

$ cargo test --test gt710_bench_test
thread 'c4_runs_only_three_core_and_three_gpc_after_handshake' panicked at tests/gt710_bench_test.rs:213:5: assertion `left == right` failed
Exit 101 → 101

$ cargo test --test gt710_c2_test
thread 'c3_pll_coefficients_and_lock_before_source_at_the_three_authorized_targets' panicked at tests/gt710_c2_test.rs:335:81: called `Result::unwrap()` on an `Err` value: NotPresent
Exit 101 → 101

$ cargo test --test gt710_coverage_cost_test
error[E0425]: cannot find function, tuple struct or tuple variant `RUNTIME_TRANSLATE` in module `encode`
Exit 101 → 101

$ cargo test --test gt710_modeset_test
thread 'captured_sink_uses_preferred_raster_and_exact_fractional_pll' panicked at tests/gt710_modeset_test.rs:463:5: assertion `left == right` failed: the established 75 Hz timing must be decoded exactly once
Exit 101 → 101

$ cargo test --test gt710_probe_encode_test
thread 'all_probe_routines_bind_their_own_code_and_literal_constant_words' panicked at tests/gt710_probe_encode_test.rs:164:93: called `Result::unwrap()` on an `Err` value: Os { code: 2, kind: NotFound, message: "No such file or directory" }
Exit 101 → 101

$ cargo test --test gt710_sampled_encode_test
thread 'warm_draws_cover_the_manifest_rendering_catalogue' panicked at tests/gt710_sampled_encode_test.rs:366:124: called `Result::unwrap()` on an `Err` value: Os { code: 2, kind: NotFound, message: "No such file or directory" }
Exit 101 → 101

$ cargo test --test gui_apps_shell_output
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `breenish_js`
Exit 101 → 101

$ cargo test --test guskit_argv
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libcollab`
Exit 101 → 101

$ cargo test --test guskit_collab
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libcollab`
Exit 101 → 101

$ cargo test --test guskit_session_dialog
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libcollab`
Exit 101 → 101

$ cargo test --test image_panel_test
error: environment variable `BREENIX_PANEL_ROOT` not defined at compile time
Exit 101 → 101

$ cargo test --test init_desktop_structure
thread 'supervised_bwm_forwards_its_startup_banner' panicked at tests/init_desktop_structure.rs:32:5: assertion failed: forwarding.contains("line.starts_with(b\"[bwm] Breenix Window Manager starting\")")
Exit 101 → 101

$ cargo test --test input_driver_coverage
thread 'input_driver_callers_are_mapped_and_registration_is_shared' panicked at tests/input_driver_coverage.rs:29:9: missing coverage row: absolute device pending Q1
Exit 101 → 101

$ cargo test --test input_replay_runtime
error[E0425]: cannot find function `arch_without_interrupts` in the crate root
Exit 101 → 0

$ cargo test --test input_replay_worker
thread 'mailbox_keeps_scheduler_queries_lock_free_and_serializes_transactions' panicked at tests/input_replay_worker.rs:159:48: called `Result::unwrap_err()` on an `Ok` value: Receipt { calls: 2, posted: 4, ring: 4 }
Exit 101 → 101

$ cargo test --test input_stream_structure
thread 'input_core_has_no_architecture_conditionals' panicked at tests/input_stream_structure.rs:191:5: architecture conditionals in input core: ["/Users/wrb/fun/code/breenix.worktrees/fx/host-green/kernel/src/input/stream.rs: #[cfg(target_arch=\"x86_64\")]", "/Users/wrb/fun/code/breenix.worktrees/fx/host-green/kernel/src/input/host/diagnostics.rs: #[cfg(target_arch=\"x86_64\")]", "/Users/wrb/fun/code/breenix.worktrees/fx/host-green/kernel/src/input/host/diagnostics.rs: #[cfg(target_arch=\"aarch64\")]", "/Users/wrb/fun/code/breenix.worktrees/fx/host-green/kernel/src/input/host/diagnostics.rs: #[cfg(target_arch=\"x86_64\")]", "/Users/wrb/fun/code/breenix.worktrees/fx/host-green/kernel/src/input/host/diagnostics.rs: #[cfg(target_arch=\"x86_64\")]"]
Exit 101 → 101

$ cargo test --test kernel_build_test
error[E0432]: unresolved import `super::clock::perf`
Exit 101 → 0

$ cargo test --test libc-malloc-interim-cases
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `stdlib`
Exit 101 → 101

$ cargo test --test libc-string-words-cases
error[E0583]: file not found for module `mem_asm`
Exit 101 → 101

$ cargo test --test libc_alloc_cache
error: macro-expanded `extern crate` items cannot shadow names passed with `--extern`
Exit 101 → 101

$ cargo test --test libc_shell_foundation_host
error[E0433]: failed to resolve: could not find `crt` in the crate root
Exit 101 → 101

$ cargo test --test libc_termios
error[E0425]: cannot find function `syscall0` in module `raw`
Exit 101 → 101

$ cargo test --test loopback_pump_structure
thread 'pinned_hold_credits_deliver_once_on_the_home_cpu' panicked at tests/loopback_pump_structure.rs:4507:5: host probe compile: error[E0433]: failed to resolve: use of unresolved module or unlinked crate `rq`
Exit 101 → 101

$ cargo test --test metal_breenfs_upgrade
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `metal_efi`
Exit 101 → 101

$ cargo test --test metal_replace_usr_host
error[E0432]: unresolved import `crate::live_flash`
Exit 101 → 101

$ cargo test --test metal_replace_usr_reconcile
error[E0432]: unresolved import `crate::live_flash`
Exit 101 → 101

$ cargo test --test metal_slot_transaction
error[E0432]: unresolved import `crate::live_flash`
Exit 101 → 101

$ cargo test --test metal_userland_flash
error[E0432]: unresolved import `crate::live_flash`
Exit 101 → 101

$ cargo test --test native_boot_grid_resize
error[E0433]: failed to resolve: unresolved import
Exit 101 → 0

$ cargo test --test quiet_console
error[E0433]: failed to resolve: unresolved import
Exit 101 → 0

$ cargo test --test screen_capture_test
error[E0432]: unresolved import `screen_capture`
Exit 101 → 101

$ cargo test --test sdk_isolation
ModuleNotFoundError: No module named 'userspace_generation'
Exit 101 → 101

$ cargo test --test self_host_tools
thread 'aarch64_text_bytes_match_arm_encoding_fixture' panicked at tests/self_host_tools.rs:93:10: called `Result::unwrap()` on an `Err` value: Os { code: 2, kind: NotFound, message: "No such file or directory" }
Exit 101 → 0

$ cargo test --test service_logs_recovery
thread 'ring_overrun_is_reported' panicked at tests/service_logs_recovery.rs:11:105: called `Result::unwrap()` on an `Err` value: Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
Exit 101 → 101

$ cargo test --test softirq_deferral_structure
thread 'softirq_reexport_is_rustfmt_clean' panicked at tests/softirq_deferral_structure.rs:113:5: assertion failed: std::process::Command::new("rustfmt").current_dir(root).args(["--check",
Exit 101 → 101

$ cargo test --test strand_handoff_structure
thread 'injection_stimulus_default_is_idle_gated_and_live_widening_is_cfg_only' panicked at tests/strand_handoff_structure.rs:1927:5: injection gate reads this CPU's idle_thread
Exit 101 → 101

$ cargo test --test subreaper_reparent
thread 'production_prctl_requests' panicked at tests/subreaper_reparent.rs:42:5: error[E0433]: failed to resolve: could not find `memory` in the crate root
Exit 101 → 101

$ cargo test --test suite_intent_test
error[E0433]: failed to resolve: there are too many leading `super` keywords
Exit 101 → 101

$ cargo test --test suite_manifests
thread 'metal_stream_is_independent_and_resolves_its_measures' panicked at tests/suite_manifests.rs:1864:5: assertion `left == right` failed
Exit 101 → 101

$ cargo test --test suite_screen_test
error[E0433]: failed to resolve: there are too many leading `super` keywords
Exit 101 → 101

$ cargo test --test teardown_rustfmt_structure
thread 'teardown_provider_is_rustfmt_clean' panicked at tests/teardown_rustfmt_structure.rs:12:5: full-provider rustfmt failed: Diff in /Users/wrb/fun/code/breenix.worktrees/fx/host-green/kernel/src/tracing/providers/teardown.rs:1406:
Exit 101 → 101

$ cargo test --test teardown_structure
thread 'a_fatal_el1_redirect_cannot_abandon_its_scheduler_guard' panicked at tests/teardown_structure.rs:1216:49: an EL1 fault on the scheduler's owner CPU cannot return to idle with the guard stranded
Exit 101 → 101

$ cargo test --test ttbr0_shadow_reconciliation_structure
thread 'the_asid_tag_is_constructed_in_one_place' panicked at tests/ttbr0_shadow_reconciliation_structure.rs:2596:5: these sites build an ASID field themselves instead of calling `bind_process_root`, so the ASID they install is not one the allocator gave that address space: [
Exit 101 → 101

$ cargo test --test tty_irq_pm_structure
thread 'every_tty_input_irq_handler_is_free_of_a_blocking_acquisition' panicked at tests/tty_irq_pm_structure.rs:691:50: #821 rule 6: "found 2 input entries; this rule was written against at least 4, and a census that fell below that is a rule that stopped looking"
Exit 101 → 101

$ cargo test --test ui_canonical
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `libgfx_ref`
Exit 101 → 101

$ cargo test --test ui_capture_app
error[E0432]: unresolved import `breengel::tree`
Exit 101 → 101

$ cargo test --test ui_captures
error[E0432]: unresolved imports `crate::errno`, `crate::io`, `crate::time`, `crate::types`
Exit 101 → 101

$ cargo test --test ui_click_target
thread 'reader_probe_reaches_content_instead_of_resize_chrome' panicked at tests/ui_click_target.rs:124:5: error[E0599]: no method named `hit_content` found for reference `&Window` in the current scope
Exit 101 → 101

$ cargo test --test ui_frame_schema
error[E0433]: failed to resolve: could not find `control` in `suite`
Exit 101 → 0

$ cargo test --test ui_pointer_script
thread 'attaching_a_desktop_reader_wakes_an_idle_compositor' panicked at tests/ui_pointer_script.rs:224:5: error[E0412]: cannot find type `SessionHandle` in this scope
Exit 101 → 101

$ cargo test --test ui_stored_frames
error[E0433]: failed to resolve: could not find `control` in `suite`
Exit 101 → 0

$ cargo test --test uitest_arena
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `breenix_suite`
Exit 101 → 0

$ cargo test --test userspace_markers
thread 'userspace_stage_markers_do_not_occur_in_kernel_source' panicked at tests/userspace_markers.rs:138:48: called `Result::unwrap()` on an `Err` value: Error { kind: InvalidData, message: "stream did not contain valid UTF-8" }
Exit 101 → 101

$ cargo test --test window_hit_test
thread 'hit_test_abi_layout' panicked at tests/window_hit_test.rs:36:5: assertion `left == right` failed
Exit 101 → 101

$ cargo test --test window_input_backpressure_structure
thread 'a_full_v2_ring_refuses_the_next_key_without_changing_queued_keys' panicked at tests/window_input_backpressure_structure.rs:20:5: assertion failed: ops.contains("take_while(|e| w.ring.try_push(*e))")
Exit 101 → 101

$ cargo test --test x86_boot_tests_profile_structure
thread 'context_fork_is_profile_independent' panicked at tests/x86_boot_tests_profile_structure.rs:112:5: assertion `left == right` failed
Exit 101 → 101

$ cargo test --test x86_madt_reader_bounds
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `alloc`
Exit 101 → 101

```

## Host-test crates failures on main

```text
$ cargo test --manifest-path tools/console-host-tests/Cargo.toml
error[E0433]: failed to resolve: could not find `status` in the crate root
Exit 101 → 101

$ cargo test --manifest-path tools/ext2-host-tests/Cargo.toml
thread 'errno::every_ext2_error_literal_is_classified' panicked at tests/../src/errno.rs:117:5: unclassified ext2 errors: [
Exit 101 → 0

$ cargo test --manifest-path tools/ipc-host-tests/Cargo.toml
error[E0432]: unresolved import `crate::fs::errno`
Exit 101 → 101

$ cargo test --manifest-path tools/kmem-host-tests/Cargo.toml
thread 'every_runtime_allocation_site_has_an_owner' panicked at tests/oom_inventory.rs:422:5: 13 of 1463 runtime allocation sites have no inventory row, for example:
Exit 101 → 0

$ cargo test --manifest-path tools/shmem-api-host-tests/Cargo.toml
error[E0433]: failed to resolve: could not find `window` in the crate root
Exit 101 → 0

$ cargo test --manifest-path tools/shmsem-host-tests/Cargo.toml
error[E0433]: failed to resolve: could not find `waitqueue` in `task`
Exit 101 → 0

$ cargo test --manifest-path tools/udp-host-tests/Cargo.toml
error[E0433]: failed to resolve: unresolved import
Exit 101 → 0

$ cargo test --manifest-path tools/ui-host-tests/Cargo.toml
error[E0433]: failed to resolve: use of unresolved module or unlinked crate `breenix_suite`
Exit 101 → 101

$ cargo test --manifest-path tools/unix-host-tests/Cargo.toml
error[E0432]: unresolved imports `crate::fs::attrs`, `crate::fs::vfs`
Exit 101 → 0

$ cargo test --manifest-path tools/vfs-host-tests/Cargo.toml
thread 'read_conformance::readonly_mapping_reads_holes_and_zero_fills_the_partial_tail' panicked at src/../tests/read_conformance.rs:608:5: assertion `left == right` failed
Exit 101 → 0

```

## x86-64 kernel builds failures on main

```text
$ cargo build --release --features boot_tests --target x86_64-unknown-none -p kernel --bin kernel
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

$ cargo build --release --features boot_tests,ext2_lock_race --target x86_64-unknown-none -p kernel --bin kernel
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

$ cargo build --release -p kernel --target x86_64-unknown-none --bin kernel --features boot_tests,ext2_lock_race,testing,external_test_bins
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

$ cargo build --release --features boot_tests,fs_fault_inject --target x86_64-unknown-none -p kernel --bin kernel
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

$ cargo build --release -p kernel --target x86_64-unknown-none --bin kernel --features boot_tests,fs_fault_inject,fs_fault_disarm_corrupt_inode,testing,external_test_bins
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

$ cargo build --release -p kernel --target x86_64-unknown-none --bin kernel --features boot_tests,fs_fault_inject,fs_fault_disarm_eio,testing,external_test_bins
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

$ cargo build --release -p kernel --target x86_64-unknown-none --bin kernel --features boot_tests,fs_fault_inject,fs_fault_disarm_short_read,testing,external_test_bins
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

$ cargo build --release -p kernel --target x86_64-unknown-none --bin kernel --features boot_tests,fs_fault_inject,testing,external_test_bins
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

$ cargo build --release --features boot_tests,testing,external_test_bins --target x86_64-unknown-none -p kernel --bin kernel
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

$ cargo build --release --features testing,boot_tests,x86_staged_registry,btrt --target x86_64-unknown-none -p kernel --bin kernel
error[E0609]: no field `owner_pid` on type `Result<thread::Thread, &str>`
Exit 101 → 0

```

## ARM64 kernel builds with LLVM failures on main

```text
$ cargo build --release --features boot_tests,coreproof --target aarch64-breenix-kernel.json -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64
error[E0432]: unresolved imports `super::sites::SiteId`, `super::sites::ALL`
Exit 101 → 101

```

## ARM64 kernel build with BAS failures on main

```text
$ BREENIX_KERNEL_ASSEMBLER=bas cargo build --release --target aarch64-breenix-kernel.json -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64
error: failed to run custom build command for `kernel v0.1.0 (/Users/wrb/fun/code/breenix.worktrees/fx/host-green/kernel)`
Exit 101 → 0

```

## Kernel compiler warnings

```text
$ BREENIX_KERNEL_ASSEMBLER=bas cargo build --release --target aarch64-breenix-kernel.json -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64
warning: build failed, waiting for other jobs to finish...
Final warning: none

$ cargo build --release --features dns_test_only --target x86_64-unknown-none -p kernel --bin kernel
warning: unused import: `contract_runner`
Final warning: none

$ cargo build --release --features blocking_recv_test --target x86_64-unknown-none -p kernel --bin kernel
warning: unused import: `contract_runner`
Final warning: none

$ cargo build --release --features nonblock_eagain_test --target x86_64-unknown-none -p kernel --bin kernel
warning: unused import: `contract_runner`
Final warning: none

$ cargo build --release --features kthread_test_only --target x86_64-unknown-none -p kernel --bin kernel
warning: unused import: `contract_runner`
Final warning: none

$ cargo build --release --features workqueue_test_only --target x86_64-unknown-none -p kernel --bin kernel
warning: unused import: `contract_runner`
Final warning: none

```

## Multiple failed cases in one baseline command


```text
$ python3 tests/arm64_image_layout_test.py
test_current_tree_has_shared_layout_contract (__main__.LayoutTest.test_current_tree_has_shared_layout_contract) — ValueError: cannot find NC_DMA_SIZE
test_static_geometry_and_contract (__main__.LayoutTest.test_static_geometry_and_contract) — ValueError: cannot find NC_DMA_SIZE
```

```text
$ python3 tests/boot_progress_test.py
test_hosted_suite_deadline_constructors (__main__.ProgressTest.test_hosted_suite_deadline_constructors) (suite='d1') — AssertionError: True is not false
test_long_silent_case_requires_explicit_named_allowance (__main__.ProgressTest.test_long_silent_case_requires_explicit_named_allowance) — AssertionError: ['userspace/programs/src/suite_d1.rs', 'userspace/programs/src/suite_network_shares.rs', 'userspace/programs/src/suite_runner_fixture.rs'] is not false : userspace/programs/src/suite_d1.rs
```

```text
$ python3 tests/breenfs_commit_preemption_test.py
test_cpu_work_reaches_bounded_points (__main__.CommitPreemption.test_cpu_work_reaches_bounded_points) (file='txn.rs', function='settle') — AssertionError: 'preemption_point();' not found in '{\n        self.publishable()?;\n        let result = self.settle_changes();\n        self.result(result)?;\n        #[cfg(test)]\n        self.check_space_state();\n        Ok(self.space_root)\n    }'
test_cpu_work_reaches_bounded_points (__main__.CommitPreemption.test_cpu_work_reaches_bounded_points) (file='ops.rs', function='reclaim_orphans') — AssertionError: Regex didn't match: 'for\\ ino\\ in\\ candidates\\s*\\{\\s*preemption_point\\(\\);' not found in '{\n                                                                            \n                                                          \n        let mut cursor = …
test_space_range_preempts_while_walking_and_collecting_items (__main__.CommitPreemption.test_space_range_preempts_while_walking_and_collecting_items) — AssertionError: fn range missing
test_waits_park_with_the_count_released (__main__.CommitPreemption.test_waits_park_with_the_count_released) — AssertionError: 'crate::task::park::wait(' not found in '{\n    let deadline = {\n        let (secs, nanos) = crate::time::get_monotonic_time_ns();\n        (secs * 1_000_000_000 + nanos).saturating_add(AHCI_TIMEOUT_SECS * 1_000_000_000)\n    };\n    loop {\n        if read && cr…
```

```text
$ python3 tests/breenfs_orphan_observation_test.py
test_guest_pass_requires_no_orphan_or_inode_in_stopped_scratch (__main__.OrphanObservationTests.test_guest_pass_requires_no_orphan_or_inode_in_stopped_scratch) (retained='fs root=1 object=16 type=01 offset=0 data=00\n') — AssertionError: '16' not found in 'filesystem needs exactly one valid ROOT record'
test_guest_pass_requires_no_orphan_or_inode_in_stopped_scratch (__main__.OrphanObservationTests.test_guest_pass_requires_no_orphan_or_inode_in_stopped_scratch) (retained='fs root=1 object=18446744073709551360 type=40 offset=16 data=\n') — AssertionError: '16' not found in 'filesystem needs exactly one valid ROOT record'
test_guest_pass_requires_no_orphan_or_inode_in_stopped_scratch (__main__.OrphanObservationTests.test_guest_pass_requires_no_orphan_or_inode_in_stopped_scratch) — AssertionError: False is not true
```

```text
$ python3 tests/breengel_runtime_display_test.py
test_g27_mode_one_is_accepted_and_other_inventories_refused (__main__.BreenGLRuntimeDisplay.test_g27_mode_one_is_accepted_and_other_inventories_refused) — TypeError: cannot unpack non-iterable int object
test_gpu_dispatch_still_requires_both_g20_modes (__main__.BreenGLRuntimeDisplay.test_gpu_dispatch_still_requires_both_g20_modes) — ValueError: GT 710 PCI function: expected one record, got 0
```

```text
$ python3 tests/breengel_x86_image_test.py
test_both_image_paths_install_the_same_breengel_payload_on_x86_and_arm (__main__.BreengelImageTests.test_both_image_paths_install_the_same_breengel_payload_on_x86_and_arm) (path=0, arch='x86_64') — ----------------------------------------------------------------------
test_both_image_paths_install_the_same_breengel_payload_on_x86_and_arm (__main__.BreengelImageTests.test_both_image_paths_install_the_same_breengel_payload_on_x86_and_arm) (path=0, arch='aarch64') — ----------------------------------------------------------------------
```

```text
$ python3 tests/cargo_image_stage_test.py
test_arm_cargo_image_matches_records_and_size (__main__.CargoImageStageTest.test_arm_cargo_image_matches_records_and_size) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/kd/aarch64/ld-breenix.so'
test_arm_rustc_and_cargo_share_hosted_libc (__main__.CargoImageStageTest.test_arm_rustc_and_cargo_share_hosted_libc) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/kd/aarch64/ld-breenix.so'
test_arm_self_host_image_matches_records_and_size (__main__.CargoImageStageTest.test_arm_self_host_image_matches_records_and_size) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/kd/aarch64/ld-breenix.so'
test_cargo_image_matches_records_and_size (__main__.CargoImageStageTest.test_cargo_image_matches_records_and_size) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/hosted/x86_64-breenix-hosted/release/suite-cargo'
test_combined_selection_stages_one_toolchain (__main__.CargoImageStageTest.test_combined_selection_stages_one_toolchain) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/kd/build.json'
test_d1_stages_both_target_specs (__main__.CargoImageStageTest.test_d1_stages_both_target_specs) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/kd/build.json'
test_rustc_and_cargo_share_hosted_libc (__main__.CargoImageStageTest.test_rustc_and_cargo_share_hosted_libc) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/kd/build.json'
```

```text
$ python3 tests/cargo_port_test.py
test_cargo_is_breenix_elf_with_empty_undefined_set (__main__.CargoPort.test_cargo_is_breenix_elf_with_empty_undefined_set) (arch='x86_64') — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
test_cargo_one_process_state (__main__.CargoPort.test_cargo_one_process_state) (arch='x86_64') — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-nm'
test_openssl_breenix_archives (__main__.CargoPort.test_openssl_breenix_archives) (archive='libssl.a', arch='x86_64') — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
test_openssl_breenix_archives (__main__.CargoPort.test_openssl_breenix_archives) (archive='libcrypto.a', arch='x86_64') — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
test_x1_c_dependencies_resolve_in_libc (__main__.CargoPort.test_x1_c_dependencies_resolve_in_libc) (arch='x86_64') — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
test_x1_c_dependencies_resolve_in_libc (__main__.CargoPort.test_x1_c_dependencies_resolve_in_libc) (arch='aarch64') — KeyError: 'BREENIX_X1_CARGO_MESSAGES_AARCH64'
test_arm_cargo_dynamic_relocations_are_supported (__main__.CargoPort.test_arm_cargo_dynamic_relocations_are_supported) — AssertionError: False is not true : missing hosted ARM Cargo ELF
test_cargo_is_breenix_elf_with_empty_undefined_set (__main__.CargoPort.test_cargo_is_breenix_elf_with_empty_undefined_set) (arch='aarch64') — AssertionError: False is not true : missing hosted Cargo ELF
test_cargo_one_process_state (__main__.CargoPort.test_cargo_one_process_state) (arch='aarch64') — AssertionError: False is not true : missing hosted Cargo ELF
test_openssl_breenix_archives (__main__.CargoPort.test_openssl_breenix_archives) (arch='aarch64') — AssertionError: 0 != 1 : missing successful hosted openssl-sys build
```

```text
$ python3 tests/cargo_suite_test.py
test_aarch64_suite_and_twin_replay (__main__.CargoSuite.test_aarch64_suite_and_twin_replay) — AssertionError: '4af0de1d89b99abdf23e4164ee821af89e2b12ebd13b630eb27e05d37c14b6c9' != 'd2e8fbde0080ee2ced108abb5175f2d1dd8afc732ed2a1fbafba477835da0b86'
test_suite_and_twin_replay (__main__.CargoSuite.test_suite_and_twin_replay) — AssertionError: False is not true : /Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/release/bld
```

```text
$ python3 tests/cxx_runtime_probe_test.py
test_arm_cxx_runtime_image_ready (__main__.CxxRuntimeProbeTest.test_arm_cxx_runtime_image_ready) — AssertionError: False is not true : run scripts/create_ext2_disk.sh --arch aarch64 first
test_probes_are_static_hosted_elfs (__main__.CxxRuntimeProbeTest.test_probes_are_static_hosted_elfs) (arch='x86_64', probe='static-init-order') — AssertionError: False is not true : missing /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/cxx-runtime/x86_64/static-init-order; run build.sh --arch x86_64 --cxx-runtime
test_probes_are_static_hosted_elfs (__main__.CxxRuntimeProbeTest.test_probes_are_static_hosted_elfs) (arch='x86_64', probe='guarded-static') — AssertionError: False is not true : missing /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/cxx-runtime/x86_64/guarded-static; run build.sh --arch x86_64 --cxx-runtime
test_probes_are_static_hosted_elfs (__main__.CxxRuntimeProbeTest.test_probes_are_static_hosted_elfs) (arch='x86_64', probe='containers-threads') — AssertionError: False is not true : missing /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/cxx-runtime/x86_64/containers-threads; run build.sh --arch x86_64 --cxx-runtime
test_probes_are_static_hosted_elfs (__main__.CxxRuntimeProbeTest.test_probes_are_static_hosted_elfs) (arch='aarch64', probe='static-init-order') — AssertionError: False is not true : missing /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/cxx-runtime/aarch64/static-init-order; run build.sh --arch aarch64 --cxx-runtime
test_probes_are_static_hosted_elfs (__main__.CxxRuntimeProbeTest.test_probes_are_static_hosted_elfs) (arch='aarch64', probe='guarded-static') — AssertionError: False is not true : missing /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/cxx-runtime/aarch64/guarded-static; run build.sh --arch aarch64 --cxx-runtime
test_probes_are_static_hosted_elfs (__main__.CxxRuntimeProbeTest.test_probes_are_static_hosted_elfs) (arch='aarch64', probe='containers-threads') — AssertionError: False is not true : missing /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/cxx-runtime/aarch64/containers-threads; run build.sh --arch aarch64 --cxx-runtime
```

```text
$ python3 tests/cxx_runtime_test.py
test_archives_build_both_arches (__main__.CxxRuntimeTest.test_archives_build_both_arches) — ----------------------------------------------------------------------
test_configure_follows_ruling_86 (__main__.CxxRuntimeTest.test_configure_follows_ruling_86) — ----------------------------------------------------------------------
test_ostream_compiles_and_links_both_arches (__main__.CxxRuntimeTest.test_ostream_compiles_and_links_both_arches) (arch='x86_64') — ----------------------------------------------------------------------
test_ostream_compiles_and_links_both_arches (__main__.CxxRuntimeTest.test_ostream_compiles_and_links_both_arches) (arch='aarch64') — ----------------------------------------------------------------------
test_platform_module_static_only (__main__.CxxRuntimeTest.test_platform_module_static_only) — ----------------------------------------------------------------------
test_runtime_diagnostics_match_record (__main__.CxxRuntimeTest.test_runtime_diagnostics_match_record) (arch='x86_64') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/cxx-runtime/x86_64/record.json'
test_runtime_diagnostics_match_record (__main__.CxxRuntimeTest.test_runtime_diagnostics_match_record) (arch='aarch64') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/cxx-runtime/aarch64/record.json'
test_cxx_runtime_symbols_resolve (__main__.CxxRuntimeTest.test_cxx_runtime_symbols_resolve) (arch='x86_64') — AssertionError: False is not true : missing required archive: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/cxx-runtime/x86_64/lib/libc++.a
test_cxx_runtime_symbols_resolve (__main__.CxxRuntimeTest.test_cxx_runtime_symbols_resolve) (arch='aarch64') — AssertionError: False is not true : missing required archive: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/cxx-runtime/aarch64/lib/libc++.a
```

```text
$ python3 tests/demo_review_test.py
test_confetti_frame_batches_200_particles (__main__.Review.test_confetti_frame_batches_200_particles) — ValueError: max() iterable argument is empty
test_demo_resize_publishes_every_ball_inside (__main__.Review.test_demo_resize_publishes_every_ball_inside) — ValueError: max() iterable argument is empty
test_present_error_reports_failure_without_panicking (__main__.Review.test_present_error_reports_failure_without_panicking) (app='biconkit') — ValueError: max() iterable argument is empty
test_present_error_reports_failure_without_panicking (__main__.Review.test_present_error_reports_failure_without_panicking) (app='confetti') — ValueError: max() iterable argument is empty
test_present_error_reports_failure_without_panicking (__main__.Review.test_present_error_reports_failure_without_panicking) (app='demo') — ValueError: max() iterable argument is empty
test_present_error_reports_failure_without_panicking (__main__.Review.test_present_error_reports_failure_without_panicking) (app='particles') — ValueError: max() iterable argument is empty
test_present_error_reports_failure_without_panicking (__main__.Review.test_present_error_reports_failure_without_panicking) (app='rectangles') — ValueError: max() iterable argument is empty
```

```text
$ python3 tests/display_consumer_admission_test.py
test_consumers_admit_before_modes_and_reject_refusal (__main__.DisplayAdmissionTest.test_consumers_admit_before_modes_and_reject_refusal) (consumer='resolution') — AssertionError: 1 != 0 : error[E0599]: no method named `current_mode` found for struct `Modes` in the current scope
test_consumers_admit_before_modes_and_reject_refusal (__main__.DisplayAdmissionTest.test_consumers_admit_before_modes_and_reject_refusal) (consumer='usb') — AssertionError: 1 != 0 : error[E0599]: no method named `current_mode` found for struct `Modes` in the current scope
```

```text
$ python3 tests/effort_target_guard_test.py
test_lane_commit_pushed_under_another_name_is_refused (__main__.EffortTargetGuardTest.test_lane_commit_pushed_under_another_name_is_refused) — AssertionError: False is not true : Missing breenix-runs; run scripts/build-host-test-tools.sh from the repository root
test_real_launcher_dry_invocations (__main__.EffortTargetGuardTest.test_real_launcher_dry_invocations) — AssertionError: False is not true : Missing breenix-runs; run scripts/build-host-test-tools.sh from the repository root
```

```text
$ python3 tests/ext2_mount_data_io_test.py
test_reserved_blocks_transfer_without_namespace_and_publish_after_data (__main__.MountDataIo.test_reserved_blocks_transfer_without_namespace_and_publish_after_data) — ValueError: substring not found
test_service_releases_namespace_before_data_write (__main__.MountDataIo.test_service_releases_namespace_before_data_write) — AssertionError: error[E0433]: failed to resolve: unresolved import
```

```text
$ python3 tests/ext2_removal_pressure_test.py
test_removal_keeps_exclusion_shrink_wait_and_errors_on_both_mounts (__main__.RemovalPressure.test_removal_keeps_exclusion_shrink_wait_and_errors_on_both_mounts) — ValueError: substring not found
test_unlink_and_rmdir_use_a_nonallocating_guard (__main__.RemovalPressure.test_unlink_and_rmdir_use_a_nonallocating_guard) — AssertionError: 0 != 1
```

```text
$ python3 tests/gpu_expect_test.py
test_pictured_breengel_cases_have_visual_expectations (__main__.GpuExpect.test_pictured_breengel_cases_have_visual_expectations) (case='composition/takeover-giveback') — AssertionError: Regex didn't match: '[A-Za-z][A-Za-z -]* \\(#[0-9A-Fa-f]{6}\\)' not found in 'Fixed stage renderer: breengel, target "fixed inputs", one passed composition/takeover-giveback tile, key 20 ms, elapsed 250 ms, fps 60, no thumbnails or spotlight; boundary from the sca…
test_pictured_breengel_cases_have_visual_expectations (__main__.GpuExpect.test_pictured_breengel_cases_have_visual_expectations) (case='panel/handoff') — AssertionError: Regex didn't match: '[A-Za-z][A-Za-z -]* \\(#[0-9A-Fa-f]{6}\\)' not found in 'Fixed stage renderer: breengel, target "fixed inputs", one passed panel/handoff tile, key 20 ms, elapsed 250 ms, fps 60, no thumbnails or spotlight; boundary from the scanout record.'
test_pictured_breengel_cases_have_visual_expectations (__main__.GpuExpect.test_pictured_breengel_cases_have_visual_expectations) (case='panel/between-cases') — AssertionError: Regex didn't match: '[A-Za-z][A-Za-z -]* \\(#[0-9A-Fa-f]{6}\\)' not found in 'Fixed stage renderer: breengel, target "fixed inputs", one passed panel/between-cases tile, key 20 ms, elapsed 250 ms, fps 60, no thumbnails or spotlight; boundary from the scanout recor…
test_pictured_breengel_cases_have_visual_expectations (__main__.GpuExpect.test_pictured_breengel_cases_have_visual_expectations) (case='panel/cursor-restore') — AssertionError: Regex didn't match: '[A-Za-z][A-Za-z -]* \\(#[0-9A-Fa-f]{6}\\)' not found in 'Fixed stage renderer: breengel, target "fixed inputs", one passed panel/cursor-restore tile, key 20 ms, elapsed 250 ms, fps 60, no thumbnails or spotlight; boundary from the scanout reco…
test_pictured_breengel_cases_have_visual_expectations (__main__.GpuExpect.test_pictured_breengel_cases_have_visual_expectations) (case='panel/cursor-trail-detected') — AssertionError: Regex didn't match: '[A-Za-z][A-Za-z -]* \\(#[0-9A-Fa-f]{6}\\)' not found in 'Fixed stage renderer: breengel, target "fixed inputs", one passed panel/cursor-trail-detected tile, key 20 ms, elapsed 250 ms, fps 60, no thumbnails or spotlight; boundary from the scano…
test_pictured_breengel_cases_have_visual_expectations (__main__.GpuExpect.test_pictured_breengel_cases_have_visual_expectations) (case='panel/kernel-screens') — AssertionError: Regex didn't match: '[A-Za-z][A-Za-z -]* \\(#[0-9A-Fa-f]{6}\\)' not found in 'Fixed production console renderer: body lines "Breenix console: fixed approval input" and "SUITE breengel CASE panel/cursor-trail-detected PASS ms=20"; 1 passed of 401, elapsed 679 s, fo…
```

```text
$ python3 tests/gpu_test_control_reset_test.py
test_disarm_resets_gpu_and_window_gauges_on_both_architectures (__main__.DisarmGauge.test_disarm_resets_gpu_and_window_gauges_on_both_architectures) (arch='x86_64') — ----------------------------------------------------------------------
test_disarm_resets_gpu_and_window_gauges_on_both_architectures (__main__.DisarmGauge.test_disarm_resets_gpu_and_window_gauges_on_both_architectures) (arch='aarch64') — ----------------------------------------------------------------------
```

```text
$ python3 tests/gt710_alpha_report_test.py
test_final_head_proof_binds_pr_and_driver_exit_cause (__main__.AlphaReport.test_final_head_proof_binds_pr_and_driver_exit_cause) — ValueError: missing checkpoint isolation/client-cannot-scanout end
test_retained_definition_scores_alpha_and_refuses_bad_evidence (__main__.AlphaReport.test_retained_definition_scores_alpha_and_refuses_bad_evidence) — ValueError: missing checkpoint isolation/client-cannot-scanout end
test_alpha_row_judges_each_selected_case (__main__.AlphaReport.test_alpha_row_judges_each_selected_case) — AssertionError: Lists differ: [('alpha/suite', 'FAIL')] != [('alpha/suite', 'PASS')]
```

```text
$ python3 tests/gt710_breengel_evidence_test.py
test_composition_accepts_matching_latched_observations (__main__.Evidence.test_composition_accepts_matching_latched_observations) — AssertionError: 'FAIL' != 'PASS'
test_composition_rejects_missing_scanout_row (__main__.Evidence.test_composition_rejects_missing_scanout_row) — AssertionError: 'boundaries' not found in 'missing checkpoint composition/backend-error end'
test_composition_rejects_unconfirmed_observation (__main__.Evidence.test_composition_rejects_unconfirmed_observation) — AssertionError: 'latched' not found in 'missing checkpoint composition/backend-error end'
test_composition_rejects_wrong_binding_record_naming_requested_resource (__main__.Evidence.test_composition_rejects_wrong_binding_record_naming_requested_resource) — AssertionError: 'wrong binding' not found in 'missing checkpoint composition/backend-error end'
```

```text
$ python3 tests/gt710_breengel_selection_test.py
test_screen_records_validate_without_changing_case_accounting (__main__.BreengelSelection.test_screen_records_validate_without_changing_case_accounting) (step=1) — ValueError: missing checkpoint composition/backend-error end
test_screen_records_validate_without_changing_case_accounting (__main__.BreengelSelection.test_screen_records_validate_without_changing_case_accounting) (step=2) — ValueError: missing checkpoint composition/backend-error end
test_composition_scorer_rejects_missing_and_failed_selected_cases (__main__.BreengelSelection.test_composition_scorer_rejects_missing_and_failed_selected_cases) — AssertionError: 'FAIL' != 'PASS'
test_scorer_allows_failures_only_outside_selection (__main__.BreengelSelection.test_scorer_allows_failures_only_outside_selection) — AssertionError: 'FAIL' != 'PASS'
test_scorer_rejects_missing_and_failed_selected_cases (__main__.BreengelSelection.test_scorer_rejects_missing_and_failed_selected_cases) — AssertionError: 'FAIL' != 'PASS'
test_scorer_requires_each_picture_digest (__main__.BreengelSelection.test_scorer_requires_each_picture_digest) — AssertionError: 'FAIL' != 'PASS'
test_stage_scorer_rejects_missing_and_failed_added_cases (__main__.BreengelSelection.test_stage_scorer_rejects_missing_and_failed_added_cases) — AssertionError: 'FAIL' != 'PASS'
```

```text
$ python3 tests/gt710_cold_selection_test.py
test_completed_selection_keeps_case_and_upload_checks (__main__.ColdSelection.test_completed_selection_keeps_case_and_upload_checks) — AssertionError: 1 != 0
test_ordinary_aggregate_uses_the_same_refusal_rule (__main__.ColdSelection.test_ordinary_aggregate_uses_the_same_refusal_rule) — AssertionError: 1 != 0
test_tail_is_bound_and_disk_failure_stays_a_failure (__main__.ColdSelection.test_tail_is_bound_and_disk_failure_stays_a_failure) — AssertionError: 1 != 0
test_post_sequence_partial_diagnostic_preserves_complete_evidence (gt710_wm_step_test.WmStep.test_post_sequence_partial_diagnostic_preserves_complete_evidence) (tail='ADY window-manager\n[DISPATCH_STRAND_CENSUS:seq=694:tick=139251:ms=697713:saved=837:stranded=0:tids=-:tid_overflow=0:ledger_overflow=0:save_no_thread=0:idle_no_stack=0:kthread_no_info=0:user_no_kstack=0:sig_deliverable_us') — AssertionError: 0 != 1
```

```text
$ python3 tests/gt710_completion_milestone_test.py
test_completion_record_reaches_its_milestone_validator (__main__.CompletionMilestone.test_completion_record_reaches_its_milestone_validator) — ValueError: console and GPU suites require production build.profile
test_graphics_record_reaches_its_milestone_validator (__main__.CompletionMilestone.test_graphics_record_reaches_its_milestone_validator) — ValueError: console and GPU suites require production build.profile
```

```text
$ python3 tests/gt710_coverage_cost_test.py
test_compact_producer_round_trip_and_refusals (__main__.CoverageCost.test_compact_producer_round_trip_and_refusals) — KeyError: 'values'
test_encoded_stream_cost (__main__.CoverageCost.test_encoded_stream_cost) — TypeError: 'NoneType' object is not subscriptable
```

```text
$ python3 tests/gt710_logical_mode_path_test.py
test_mode_hook_publishes_only_confirmed_switches (__main__.LogicalModePath.test_mode_hook_publishes_only_confirmed_switches) — ----------------------------------------------------------------------
test_viewport_is_in_the_notified_update_and_high_console_avoids_userd (__main__.LogicalModePath.test_viewport_is_in_the_notified_update_and_high_console_avoids_userd) — ----------------------------------------------------------------------
```

```text
$ python3 tests/gt710_output_perturb_test.py
test_one_shot_restore_counter_and_backend_refusals (__main__.OutputPerturb.test_one_shot_restore_counter_and_backend_refusals) (arch='x86_64') — ----------------------------------------------------------------------
test_one_shot_restore_counter_and_backend_refusals (__main__.OutputPerturb.test_one_shot_restore_counter_and_backend_refusals) (arch='aarch64') — ----------------------------------------------------------------------
```

```text
$ python3 tests/gt710_panic_route_test.py
test_stopped_panic_companion_rejects_bad_lifecycle_or_build (__main__.PanicRoute.test_stopped_panic_companion_rejects_bad_lifecycle_or_build) (file='commit') — ----------------------------------------------------------------------
test_stopped_panic_companion_rejects_bad_lifecycle_or_build (__main__.PanicRoute.test_stopped_panic_companion_rejects_bad_lifecycle_or_build) (file='run.json') — ----------------------------------------------------------------------
test_stopped_panic_companion_rejects_bad_lifecycle_or_build (__main__.PanicRoute.test_stopped_panic_companion_rejects_bad_lifecycle_or_build) (file='events.jsonl') — ----------------------------------------------------------------------
test_stopped_panic_companion_rejects_bad_lifecycle_or_build (__main__.PanicRoute.test_stopped_panic_companion_rejects_bad_lifecycle_or_build) (file='events.jsonl') — ----------------------------------------------------------------------
test_stopped_panic_companion_rejects_bad_lifecycle_or_build (__main__.PanicRoute.test_stopped_panic_companion_rejects_bad_lifecycle_or_build) (file='serial.txt') — ----------------------------------------------------------------------
```

```text
$ python3 tests/gt710_performance_report_test.py
test_full_gate_and_mutations (__main__.PerformanceReport.test_full_gate_and_mutations) — ValueError: missing checkpoint isolation/client-cannot-scanout end
test_complete_86_capture_reaches_the_six_performance_failures (__main__.PerformanceReport.test_complete_86_capture_reaches_the_six_performance_failures) — AssertionError: Lists differ: [] != ['performance/clear-rate-2560', 'performan[149 chars]560']
```

```text
$ python3 tests/gt710_present_miss_trace_test.py
test_middle_frame_survives_and_success_is_silent (__main__.PresentMissTrace.test_middle_frame_survives_and_success_is_silent) — AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `window` in the crate root
test_miss_definitions (__main__.PresentMissTrace.test_miss_definitions) — AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `window` in the crate root
```

```text
$ python3 tests/gt710_present_retirement_test.py
test_completed_native_repaint_retires_the_logical_client_binding (__main__.PresentRetirement.test_completed_native_repaint_retires_the_logical_client_binding) — ----------------------------------------------------------------------
test_return_to_console_releases_copy_sources_but_preserves_pending_count (__main__.PresentRetirement.test_return_to_console_releases_copy_sources_but_preserves_pending_count) — AssertionError: 'native_console_restored()' not found in "pub(super) fn restore() -> Result<(), i64> {\n    let owned = with_core(|c| !c.display.stack.is_empty()).unwrap_or(false);\n    let Some(_presentation) = crate::console::vt::Presentation::begin(owned) else {\n        // Th…
```

```text
$ python3 tests/gt710_profile_test.py
test_capture_records_verified_build_profile (__main__.Profiles.test_capture_records_verified_build_profile) (profile='production') — AttributeError: 'Driver' object has no attribute 'migration_phase'
test_capture_records_verified_build_profile (__main__.Profiles.test_capture_records_verified_build_profile) (profile='gpu-core') — AttributeError: 'Driver' object has no attribute 'migration_phase'
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (suites='console') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (driver='console') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (suites='gpu') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (driver='gpu') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (suites='console,gpu') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (driver='console,gpu') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (suites='gt710') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (driver='gt710') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (suites='all') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
test_only_named_core_diagnostic_selects_probe (__main__.Profiles.test_only_named_core_diagnostic_selects_probe) (driver='all') — ValueError: gt710 diagnostic needs a default/probe boot without suites or injection
```

```text
$ python3 tests/gt710_readback_fence_wait_test.py
test_composition_render_completes_without_a_tick_handoff (__main__.ReadbackFenceWait.test_composition_render_completes_without_a_tick_handoff) — ----------------------------------------------------------------------
test_present_acceptance_completes_without_a_tick_handoff (__main__.ReadbackFenceWait.test_present_acceptance_completes_without_a_tick_handoff) — ----------------------------------------------------------------------
test_readback_completes_on_receipt_without_a_tick_handoff (__main__.ReadbackFenceWait.test_readback_completes_on_receipt_without_a_tick_handoff) — ----------------------------------------------------------------------
test_submit_admission_completes_on_receipt_without_a_tick_handoff (__main__.ReadbackFenceWait.test_submit_admission_completes_on_receipt_without_a_tick_handoff) — ----------------------------------------------------------------------
test_window_replay_completes_without_a_tick_handoff (__main__.ReadbackFenceWait.test_window_replay_completes_without_a_tick_handoff) — ----------------------------------------------------------------------
```

```text
$ python3 tests/gt710_reset_retirement_test.py
test_lost_native_resource_releases_its_registry_pin (__main__.ResetRetirement.test_lost_native_resource_releases_its_registry_pin) — ----------------------------------------------------------------------
test_retired_native_context_drops_registry_after_reset (__main__.ResetRetirement.test_retired_native_context_drops_registry_after_reset) — ----------------------------------------------------------------------
```

```text
$ python3 tests/gt710_resources_report_test.py
test_screen_records_are_additive_but_still_validated (__main__.ResourcesReport.test_screen_records_are_additive_but_still_validated) — ValueError: missing checkpoint isolation/client-cannot-scanout end
test_standard_wait_record_belongs_to_the_running_manifest_case (__main__.ResourcesReport.test_standard_wait_record_belongs_to_the_running_manifest_case) — ValueError: missing checkpoint isolation/client-cannot-scanout end
test_suite_records_all_results_but_requires_only_step_passes (__main__.ResourcesReport.test_suite_records_all_results_but_requires_only_step_passes) — ValueError: missing checkpoint isolation/client-cannot-scanout end
test_capture_binds_two_completed_clean_boots_and_report (__main__.ResourcesReport.test_capture_binds_two_completed_clean_boots_and_report) — AssertionError: Lists differ: ['PASS', 'FAIL', 'PASS'] != ['PASS', 'PASS', 'PASS']
```

```text
$ python3 tests/gt710_retained_verdict_test.py
test_breengel_cli_saves_pass_and_failed_selected_case (__main__.RetainedVerdict.test_breengel_cli_saves_pass_and_failed_selected_case) — AssertionError: 1 != 0
test_canonical_verdict_recomputes_saved_breengel_result (__main__.RetainedVerdict.test_canonical_verdict_recomputes_saved_breengel_result) — AssertionError: False is not true : {'reached': 0, 'total': 1, 'passed': False, 'reason': 'BreenGL results differ from retained evidence or failed'}
test_local_replay_preserves_runtime_identity_and_refuses_runtime_changes (__main__.RetainedVerdict.test_local_replay_preserves_runtime_identity_and_refuses_runtime_changes) — AssertionError: 1 != 0
```

```text
$ python3 tests/gt710_stall_snapshot_test.py
test_first_refusing_registers_survive_zero_reads_until_worker_takes_them (__main__.StallSnapshot.test_first_refusing_registers_survive_zero_reads_until_worker_takes_them) — ----------------------------------------------------------------------
test_two_engine_faults_and_forced_reset_capture_once_outside_core (__main__.StallSnapshot.test_two_engine_faults_and_forced_reset_capture_once_outside_core) — ----------------------------------------------------------------------
```

```text
$ python3 tests/gt710_two_boot_acceptance_test.py
test_acceptance_retains_each_boot_binding_and_named_control (__main__.TwoBootAcceptance.test_acceptance_retains_each_boot_binding_and_named_control) — ValueError: core producer capture incomplete, dirty, gapped or wrong commit
test_both_captures_require_the_requested_build_tools_and_clean_exit (__main__.TwoBootAcceptance.test_both_captures_require_the_requested_build_tools_and_clean_exit) — ValueError: core producer capture incomplete, dirty, gapped or wrong commit
test_explicit_final_producer_sha_keeps_retained_capture_identities (__main__.TwoBootAcceptance.test_explicit_final_producer_sha_keeps_retained_capture_identities) — ValueError: core producer capture incomplete, dirty, gapped or wrong commit
test_producer_requires_gpu_capture_as_well_as_console_and_core (__main__.TwoBootAcceptance.test_producer_requires_gpu_capture_as_well_as_console_and_core) — ValueError: core producer capture incomplete, dirty, gapped or wrong commit
```

```text
$ python3 tests/gt710_upload_lifetime_test.py
test_gpu_companion_authenticates_and_retains_startup_bulk (__main__.UploadLifetime.test_gpu_companion_authenticates_and_retains_startup_bulk) — ValueError: core producer capture incomplete, dirty, gapped or wrong commit
test_suite_entry_points_capture_startup_before_the_one_use_upload (__main__.UploadLifetime.test_suite_entry_points_capture_startup_before_the_one_use_upload) (suite='gpu') — ----------------------------------------------------------------------
```

```text
$ python3 tests/k6_link_record_test.py
test_k6_link_lines_recorded (__main__.K6LinkRecord.test_k6_link_lines_recorded) (link='bas') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded (__main__.K6LinkRecord.test_k6_link_lines_recorded) (link='bld') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded (__main__.K6LinkRecord.test_k6_link_lines_recorded) (link='bar') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded (__main__.K6LinkRecord.test_k6_link_lines_recorded) (link='bnm') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded (__main__.K6LinkRecord.test_k6_link_lines_recorded) (link='bcc') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded (__main__.K6LinkRecord.test_k6_link_lines_recorded) (link='bmake') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded (__main__.K6LinkRecord.test_k6_link_lines_recorded) (link='panic-abort') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded (__main__.K6LinkRecord.test_k6_link_lines_recorded) (link='catch-unwind') — ValueError: cannot resolve -lbunwind in the linker's -L directories
test_k6_link_lines_recorded_aarch64 (__main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64) (link='bas') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded_aarch64 (__main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64) (link='bld') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded_aarch64 (__main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64) (link='bar') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded_aarch64 (__main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64) (link='bnm') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded_aarch64 (__main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64) (link='bcc') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded_aarch64 (__main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64) (link='bmake') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded_aarch64 (__main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64) (link='panic-abort') — ValueError: cannot resolve -lc in the linker's -L directories
test_k6_link_lines_recorded_aarch64 (__main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64) (link='catch-unwind') — ValueError: cannot resolve -lbunwind in the linker's -L directories
test_k6_link_lines_recorded (__main__.K6LinkRecord.test_k6_link_lines_recorded) — AssertionError: Items in the first set but not the second:
test_k6_link_lines_recorded_aarch64 (__main__.K6LinkRecord.test_k6_link_lines_recorded_aarch64) — AssertionError: Items in the first set but not the second:
```

```text
$ python3 tests/llvm_port_test.py
test_configure_follows_ruling_90 (__main__.LlvmPortTest.test_configure_follows_ruling_90) — ----------------------------------------------------------------------
test_llvm_diagnostics_match_record (__main__.LlvmPortTest.test_llvm_diagnostics_match_record) (arch='x86_64') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/llvm-port/x86_64/record.json'
test_llvm_diagnostics_match_record (__main__.LlvmPortTest.test_llvm_diagnostics_match_record) (arch='aarch64') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/llvm-port/aarch64/record.json'
test_llvm_libraries_build_both_arches (__main__.LlvmPortTest.test_llvm_libraries_build_both_arches) — ----------------------------------------------------------------------
test_support_patch_leaves_pinned_llvm_clean (__main__.LlvmPortTest.test_support_patch_leaves_pinned_llvm_clean) — ----------------------------------------------------------------------
test_llc_is_static_breenix_elf (__main__.LlvmPortTest.test_llc_is_static_breenix_elf) (arch='x86_64', tool='llc') — AssertionError: False is not true : missing hosted ELF: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/llvm/x86_64/llc
test_llc_is_static_breenix_elf (__main__.LlvmPortTest.test_llc_is_static_breenix_elf) (arch='x86_64', tool='llvm-mc') — AssertionError: False is not true : missing hosted ELF: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/llvm/x86_64/llvm-mc
test_llc_is_static_breenix_elf (__main__.LlvmPortTest.test_llc_is_static_breenix_elf) (arch='aarch64', tool='llc') — AssertionError: False is not true : missing hosted ELF: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/llvm/aarch64/llc
test_llc_is_static_breenix_elf (__main__.LlvmPortTest.test_llc_is_static_breenix_elf) (arch='aarch64', tool='llvm-mc') — AssertionError: False is not true : missing hosted ELF: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/llvm/aarch64/llvm-mc
```

```text
$ python3 tests/metal_console_test.py
test_console_completion_requires_disk_evidence (__main__.ConsoleTest.test_console_completion_requires_disk_evidence) — AttributeError: 'Driver' object has no attribute 'migration_phase'
test_console_input_options_are_validated_before_host_access (__main__.ConsoleTest.test_console_input_options_are_validated_before_host_access) — AttributeError: 'types.SimpleNamespace' object has no attribute 'inject'
test_wrong_password_right_password_computation_and_reacquisition_are_required (__main__.ConsoleTest.test_wrong_password_right_password_computation_and_reacquisition_are_required) — AttributeError: 'Driver' object has no attribute 'migration_phase'
test_staged_shadow_permissions_and_target_and_malformed_hash_refusal (__main__.ConsoleTest.test_staged_shadow_permissions_and_target_and_malformed_hash_refusal) — AssertionError: False is not true : Missing or stale console hash helper: run scripts/build-host-test-tools.sh (CONSOLE_HASH_HELPER may select an existing executable)
test_suite_replay_chunks_fit_the_uart_without_interactive_delays (__main__.ConsoleTest.test_suite_replay_chunks_fit_the_uart_without_interactive_delays) — AssertionError: False is not true
```

```text
$ python3 tests/metal_persistent_test.py
test_default_flash_stages_only_kernel_slots (__main__.DriverPersistentTest.test_default_flash_stages_only_kernel_slots) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/.config/breenix-metal/host.env'
test_install_and_slot_intents_use_the_recorded_layout (__main__.DriverPersistentTest.test_install_and_slot_intents_use_the_recorded_layout) (version=1) — TypeError: DriverPersistentTest.test_install_and_slot_intents_use_the_recorded_layout.<locals>.assemble() got an unexpected keyword argument 'compact'
test_install_and_slot_intents_use_the_recorded_layout (__main__.DriverPersistentTest.test_install_and_slot_intents_use_the_recorded_layout) (version=3) — TypeError: DriverPersistentTest.test_install_and_slot_intents_use_the_recorded_layout.<locals>.assemble() got an unexpected keyword argument 'compact'
test_kernel_only_stages_next_with_current_userland_and_no_partition_extents (__main__.DriverPersistentTest.test_kernel_only_stages_next_with_current_userland_and_no_partition_extents) — TypeError: DriverPersistentTest.test_kernel_only_stages_next_with_current_userland_and_no_partition_extents.<locals>.assemble() got an unexpected keyword argument 'compact'
test_breenfs_layout_and_request (__main__.LayoutTest.test_breenfs_layout_and_request) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/tools/breenfs/target/debug/breenfs-mkfs'
test_slot_image_carries_its_immutable_userland_identity (__main__.LayoutTest.test_slot_image_carries_its_immutable_userland_identity) — TypeError: LayoutTest.test_slot_image_carries_its_immutable_userland_identity.<locals>.assemble() got an unexpected keyword argument 'compact'
test_three_large_slots_fit_and_oversized_upgrades_fail_before_request_creation (__main__.LayoutTest.test_three_large_slots_fit_and_oversized_upgrades_fail_before_request_creation) — ValueError: the ESP cannot hold the retained and staged slots; no install request was written
```

```text
$ python3 tests/metal_smb_test.py
test_deployed_metal_run_starts (__main__.SmbStagingTest.test_deployed_metal_run_starts) — ----------------------------------------------------------------------
test_boot_starts_helper_only_for_network_shares_and_deploy_packs_it (__main__.SmbStagingTest.test_boot_starts_helper_only_for_network_shares_and_deploy_packs_it) — AssertionError: 'users-hostssh smb-restart' not found in '#!/usr/bin/env bash\n# Installs the x86-metal tools from this checkout onto the boot host (docs/metal/README.md, "Deploying").\n#\n#   scripts/metal/metal-deploy HOST [--create] [--restart]\n#\n# HOST is the boot host\'s s…
```

```text
$ python3 tests/metal_tools_test.py
test_arm_busybox_allowances_match_acceptance (__main__.DriverTest.test_arm_busybox_allowances_match_acceptance) — AssertionError: '7d13eeb7f255ef0f301d293a824d4cbcdb6025671a3334db524bd38ae434dd2d' != 'ce78728d038e3e6db31c79155e19454ff403b8e6ff4e1d4976f0c57ffced15e2'
test_linux_evidence_write_failure_still_closes_record (__main__.DriverTest.test_linux_evidence_write_failure_still_closes_record) — AssertionError: expected call not found.
test_scorer_launch_failure_still_releases_the_boot (__main__.DriverTest.test_scorer_launch_failure_still_releases_the_boot) — AssertionError: expected call not found.
test_storage_boots_wait_only_for_what_their_shape_can_produce (__main__.DriverTest.test_storage_boots_wait_only_for_what_their_shape_can_produce) — AssertionError: Tuples differ: ('[bwm] terminal prompt read back:', 'contains') != ('[bwm] composited client frame:', 'contains')
test_tools_carry_no_site_values (__main__.PublicRepositoryTest.test_tools_carry_no_site_values) — AssertionError: '10.0.2.2' not found in ('127.0.0.1', '0.0.0.0', '255.255.255.0') : transfer-hostssh: 10.0.2.2
test_modes_and_guest_site_are_read_back_from_the_staged_image (__main__.RootStagingTest.test_modes_and_guest_site_are_read_back_from_the_staged_image) — AssertionError: False is not true : Missing or stale console hash helper: run scripts/build-host-test-tools.sh (CONSOLE_HASH_HELPER may select an existing executable)
test_proof_gpu_ordered_parts_and_shared_cap (__main__.ScreenPictureUploadTest.test_proof_gpu_ordered_parts_and_shared_cap) — AssertionError: '64 MiB' not found in 'native per-boot evidence exceeds declared byte bound'
test_build_pushes_only_stub_sources_and_replaces_stage (__main__.StagingTest.test_build_pushes_only_stub_sources_and_replaces_stage) — AssertionError: 1 != 0
```

```text
$ python3 tests/qemu_gl_test.py
test_a_named_gl_binary_replaces_the_installed_one (__main__.BootInteractiveGpuGlTest.test_a_named_gl_binary_replaces_the_installed_one) — AssertionError: 1 != 0 : ==> Commit: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa deployed=1
test_a_refused_attestation_fails_the_boot (__main__.BootInteractiveGpuGlTest.test_a_refused_attestation_fails_the_boot) — AssertionError: 'REFUSED' not found in '==> Commit: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa deployed=1\n==> Mode: probe\n'
test_a_run_without_a_window_has_spice_gl_and_no_display (__main__.BootInteractiveGpuGlTest.test_a_run_without_a_window_has_spice_gl_and_no_display) — AssertionError: 1 != 0 : ==> Commit: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa deployed=1
test_console_selects_its_gpu_without_an_extra_option (__main__.BootInteractiveGpuGlTest.test_console_selects_its_gpu_without_an_extra_option) — AssertionError: 127 != 0 : ==> Commit: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa deployed=1
test_selected_headless_watch_runs_with_system_bash (__main__.BootInteractiveGpuGlTest.test_selected_headless_watch_runs_with_system_bash) — AssertionError: 1 != 0 : ==> Commit: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa deployed=1
test_the_window_uses_cocoa_gl_on_the_gl_binary_with_the_gl_device (__main__.BootInteractiveGpuGlTest.test_the_window_uses_cocoa_gl_on_the_gl_binary_with_the_gl_device) — AssertionError: 1 != 0 : ==> Commit: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa deployed=1
test_without_the_option_nothing_changes (__main__.BootInteractiveGpuGlTest.test_without_the_option_nothing_changes) — AssertionError: 1 != 0 : ==> Commit: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa deployed=1
```

```text
$ python3 tests/remote_upgrade_test.py
test_migration_verification_syncs_using_installed_utility (__main__.UpgradePinRecovery.test_migration_verification_syncs_using_installed_utility) — AssertionError: False is not true : {'boot': '20261023T000000Z-metal', 'powerOn': 999, 'passed': False, 'sshAttempts': 4, 'error': 'ValueError: OpenSSH failed (exit 127)', 'completedAt': 1000}
test_reclaimed_layout_learns_the_new_pin_through_the_console (__main__.UpgradePinRecovery.test_reclaimed_layout_learns_the_new_pin_through_the_console) — AssertionError: False is not true : {'boot': '20261023T000000Z-metal', 'powerOn': 999, 'passed': False, 'sshAttempts': 3, 'error': 'ValueError: OpenSSH failed (exit 127)', 'completedAt': 1000}
test_stale_pin_recovers_only_through_console_and_strict_authenticated_probe (__main__.UpgradePinRecovery.test_stale_pin_recovers_only_through_console_and_strict_authenticated_probe) — AssertionError: False is not true : {'boot': '20261023T000000Z-metal', 'powerOn': 999, 'passed': False, 'sshAttempts': 3, 'error': 'ValueError: OpenSSH failed (exit 127)', 'completedAt': 1000}
```

```text
$ python3 tests/rust_host_elf_parity_test.py
test_changed_allocated_byte_breaks_parity (__main__.ElfParityTest.test_changed_allocated_byte_breaks_parity) — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
test_digest_width_changes_preserve_parity (__main__.ElfParityTest.test_digest_width_changes_preserve_parity) — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
test_renamed_symbol_breaks_parity (__main__.ElfParityTest.test_renamed_symbol_breaks_parity) — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
```

```text
$ python3 tests/rust_host_probe_test.py
test_unwind_personality_slot_is_readable_by_bunwind (__main__.StartupProbeTest.test_unwind_personality_slot_is_readable_by_bunwind) (arch='x86_64') — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
test_unwind_personality_slot_is_readable_by_bunwind (__main__.StartupProbeTest.test_unwind_personality_slot_is_readable_by_bunwind) (arch='aarch64') — FileNotFoundError: [Errno 2] No such file or directory: 'llvm-readelf'
test_arm_rust_host_build_matches_sequence_elf (__main__.StartupProbeTest.test_arm_rust_host_build_matches_sequence_elf) — AssertionError: 1 != 0 : ========================================
test_arm_sequence_image_ready (__main__.StartupProbeTest.test_arm_sequence_image_ready) — AssertionError: False is not true : run scripts/create_ext2_disk.sh --arch aarch64 first
test_built_elf_and_staged_image (__main__.StartupProbeTest.test_built_elf_and_staged_image) (arch='x86_64') — AssertionError: False is not true : missing hosted build output: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/hosted/x86_64-breenix-hosted/release/rust-host-startup-probe
test_built_elf_and_staged_image (__main__.StartupProbeTest.test_built_elf_and_staged_image) (arch='aarch64') — AssertionError: False is not true : missing hosted build output: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/hosted/aarch64-breenix-hosted/release/rust-host-startup-probe
```

```text
$ python3 tests/rust_link_image_stage_test.py
test_other_selections_stage_unchanged (__main__.RustLinkImageStageTest.test_other_selections_stage_unchanged) (selection='rustc') — FileNotFoundError: [Errno 2] No such file or directory: '/var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/tmpqp_lcruv/toolchain/rust-host/hosted-libc-x86_64.json'
test_stage_rust_link_matches_records (__main__.RustLinkImageStageTest.test_stage_rust_link_matches_records) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/rustc-port/k6/fixture/links/bas/argv.json'
```

```text
$ python3 -m unittest discover -s tests -p rust_link_suite_test.py
test_aarch64_rlib_members_skipped (rust_link_suite_test.RustLinkSuite.test_aarch64_rlib_members_skipped) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/release/bld'
test_aarch64_suite_and_replay (rust_link_suite_test.RustLinkSuite.test_aarch64_suite_and_replay) — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/release/bld'
test_rlib_members_skipped (rust_link_suite_test.RustLinkSuite.test_rlib_members_skipped) — FileNotFoundError: [Errno 2] No such file or directory: PosixPath('/Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/rustc-port/k6/fixture')
test_suite_and_replay (rust_link_suite_test.RustLinkSuite.test_suite_and_replay) — FileNotFoundError: [Errno 2] No such file or directory: PosixPath('/Users/wrb/fun/code/breenix.worktrees/fx/host-green/build/rustc-port/k6/fixture')
```

```text
$ python3 tests/rustc_port_test.py
test_x2_driver_linked_inventory (__main__.RustcPort.test_x2_driver_linked_inventory) (arch='x86_64') — ----------------------------------------------------------------------
test_x2_driver_linked_inventory (__main__.RustcPort.test_x2_driver_linked_inventory) (arch='aarch64') — ----------------------------------------------------------------------
test_x2_static_route_answered_with_citations (__main__.RustcPort.test_x2_static_route_answered_with_citations) — ----------------------------------------------------------------------
test_aarch64_float_passing_recorded (__main__.RustcPort.test_aarch64_float_passing_recorded) — AssertionError: 1 != 0 : Traceback (most recent call last):
test_aarch64_libc_so_one_process_state (__main__.RustcPort.test_aarch64_libc_so_one_process_state) — AssertionError: False is not true : libc.so is missing from --arch aarch64 --kd-libc
test_aarch64_rustc_is_dynamic_breenix_elf (__main__.RustcPort.test_aarch64_rustc_is_dynamic_breenix_elf) — AssertionError: False is not true : build the hosted twin with build.sh --rustc
test_arm_k5_pinned_inputs (__main__.RustcPort.test_arm_k5_pinned_inputs) — AssertionError: '04f82af2fb973ecdb49b896281fb30909410662c' != '666252fd61839b9e9b1bc9e777a0c84c5cf3dc6d'
test_rustc_is_dynamic_breenix_elf (__main__.RustcPort.test_rustc_is_dynamic_breenix_elf) — AssertionError: False is not true : build the hosted twin with build.sh --rustc
test_x2_driver_uses_breenix_errno_location (__main__.RustcPort.test_x2_driver_uses_breenix_errno_location) — AssertionError: 'errno_location' unexpectedly found in {'__errno_location': 'U', 'errno_location': 'U'}
```

```text
$ python3 tests/screen_perturb_acceptance_test.py
test_native_gpu_and_breengel_parsers_admit_phase_records (__main__.PerturbationAcceptance.test_native_gpu_and_breengel_parsers_admit_phase_records) (suite='gpu') — ValueError: missing checkpoint device/no-fallback intent
test_native_gpu_and_breengel_parsers_admit_phase_records (__main__.PerturbationAcceptance.test_native_gpu_and_breengel_parsers_admit_phase_records) (suite='breengel') — ValueError: missing checkpoint bmp/decode-fixtures intent
```

```text
$ python3 tests/screen_sor_crc_test.py
test_sor_r240_picture_gate_and_both_native_callers (__main__.SorContract.test_sor_r240_picture_gate_and_both_native_callers) (suite='gpu') — ValueError: missing checkpoint isolation/client-cannot-scanout end
test_sor_r240_picture_gate_and_both_native_callers (__main__.SorContract.test_sor_r240_picture_gate_and_both_native_callers) (suite='breengel') — ValueError: missing checkpoint composition/backend-error end
```

```text
$ python3 tests/serial_tx_drain_test.py
test_race (__main__.Regression.test_race) — ----------------------------------------------------------------------
test_skipped_sender_keeps_next_record_queued (__main__.Regression.test_skipped_sender_keeps_next_record_queued) — ----------------------------------------------------------------------
```

```text
$ python3 tests/server_target_test.py
test_qemu_watchdog_runner_retains_each_verdict_before_poweroff_and_files_vigil (__main__.ServerTarget.test_qemu_watchdog_runner_retains_each_verdict_before_poweroff_and_files_vigil) — ValueError: invalid VM boot identity
test_vm_generation_proofs_keep_exact_head_receipt_shape (__main__.ServerTarget.test_vm_generation_proofs_keep_exact_head_receipt_shape) — AssertionError: Lists differ: ['-C', '/Users/wrb/fun/code/breenix.worktrees/fx/host-green', 'cat-file'] != ['run', '--rm', '--network']
```

```text
$ python3 tests/stall_launchers_test.py
test_native_done_stops_guest_and_records_success (__main__.StallLaunchers.test_native_done_stops_guest_and_records_success) (platform='parallels') — AssertionError: 1 != 0 : UTC clock PASS source=UEFI guest=1795867259 host=1795867260.047 offset=-1.047s bracket=[1795867258.952,1795867260.047]
SUITE smoke DONE passed=5 failed=0 skipped=0 total=5: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48 — bash: line 84: delete_parallels_vm: command not found
test_native_done_stops_guest_and_records_success (__main__.StallLaunchers.test_native_done_stops_guest_and_records_success) (platform='vmware') — AssertionError: 1 != 0 : UTC clock PASS source=UEFI guest=1795867260 host=1795867260.183 offset=-0.183s bracket=[1795867259.086,1795867260.183]
SUITE smoke DONE passed=5 failed=0 skipped=0 total=5: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48 — bash: line 96: prune_vmware_inventory: command not found
```

```text
$ python3 tests/suite_runner_roles_test.py
test_only_admitted_role_branches_change_the_runner (__main__.RunnerRoles.test_only_admitted_role_branches_change_the_runner) — AssertionError: 'pub [5310 chars]  // The desktop gui-apps subreaper owns the b[13809 chars]   }' != 'pub [5310 chars]  // A full run as PID 1 keeps the memory reco[11370 chars]   }'
test_pid_one_bodies_equal_main (__main__.RunnerRoles.test_pid_one_bodies_equal_main) — AssertionError: 'fn h[143 chars]Some(next) = after.first() {\n        if !reap[1223 chars];\n}' != 'fn h[143 chars]Some((next, _)) = after.first() {\n        if [1297 chars];\n}'
test_sequence_has_only_the_two_d4_role_gates (__main__.RunnerRoles.test_sequence_has_only_the_two_d4_role_gates) — AssertionError: 5 != 3
```

```text
$ python3 tests/suite_verdict_test.py
test_single_and_sequence_scorers_require_the_target_registry (__main__.ToolchainTargetVerdictTests.test_single_and_sequence_scorers_require_the_target_registry) (recorded_arch='aarch64', scorer='suite-verdict.py', arch='aarch64') — AssertionError: 1 != 0 : FAIL: SUITE toolchain START cases=70 but the manifest lists 73 cases
test_single_and_sequence_scorers_require_the_target_registry (__main__.ToolchainTargetVerdictTests.test_single_and_sequence_scorers_require_the_target_registry) (recorded_arch='aarch64', scorer='suite-sequence.py', arch='aarch64') — AssertionError: 1 != 0 : FAIL toolchain: SUITE toolchain START cases=70 but the manifest lists 73 cases
0 of 1 suites passed — ======================================================================
test_single_and_sequence_scorers_require_the_target_registry (__main__.ToolchainTargetVerdictTests.test_single_and_sequence_scorers_require_the_target_registry) (recorded_arch='x86_64', scorer='suite-verdict.py', arch='aarch64') — AssertionError: 0 != 1 : PASS: milestone categories=gnu-workloads,busybox passed=18 total=18; toolchain MEMORY reclaimed=PASS free_before=1000 free_after=990 allowance=48
test_single_and_sequence_scorers_require_the_target_registry (__main__.ToolchainTargetVerdictTests.test_single_and_sequence_scorers_require_the_target_registry) (recorded_arch='x86_64', scorer='suite-sequence.py', arch='aarch64') — AssertionError: 0 != 1 : PASS toolchain: milestone categories=gnu-workloads,busybox passed=18 total=18; toolchain MEMORY reclaimed=PASS free_before=1000 free_after=990 allowance=48
```

```text
$ python3 tests/toolchain_inventory_test.py
test_classifies_fixture_diagnostics (__main__.Inventory.test_classifies_fixture_diagnostics) (name='statement expression') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/debug/bcc'
test_classifies_fixture_diagnostics (__main__.Inventory.test_classifies_fixture_diagnostics) (name='typeof') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/debug/bcc'
test_classifies_fixture_diagnostics (__main__.Inventory.test_classifies_fixture_diagnostics) (name='attribute') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/debug/bcc'
test_classifies_fixture_diagnostics (__main__.Inventory.test_classifies_fixture_diagnostics) (name='builtin') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/debug/bcc'
test_classifies_fixture_diagnostics (__main__.Inventory.test_classifies_fixture_diagnostics) (name='GNU preprocessor') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/debug/bcc'
test_classifies_fixture_diagnostics (__main__.Inventory.test_classifies_fixture_diagnostics) (name='inline asm') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/debug/bcc'
test_classifies_fixture_diagnostics (__main__.Inventory.test_classifies_fixture_diagnostics) (name='unknown option') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/debug/bcc'
test_classifies_fixture_diagnostics (__main__.Inventory.test_classifies_fixture_diagnostics) (name='other') — FileNotFoundError: [Errno 2] No such file or directory: '/Users/wrb/fun/code/breenix.worktrees/fx/host-green/toolchain/target/debug/bcc'
```

```text
$ python3 tests/ui_app_control_test.py
test_answer_replay_does_not_recapture_the_same_tree (__main__.Controls.test_answer_replay_does_not_recapture_the_same_tree) — ValueError: max() iterable argument is empty
test_modifier_release_after_last_window_closes (__main__.Controls.test_modifier_release_after_last_window_closes) — ValueError: max() iterable argument is empty
test_peer_checks_share_one_tree_snapshot (__main__.Controls.test_peer_checks_share_one_tree_snapshot) — ValueError: max() iterable argument is empty
test_pointer_waits_and_capture_are_reported (__main__.Controls.test_pointer_waits_and_capture_are_reported) — ValueError: max() iterable argument is empty
test_ready_resize_receipts_do_not_sleep (__main__.Controls.test_ready_resize_receipts_do_not_sleep) — ValueError: max() iterable argument is empty
test_tree_capture_avoids_pixels_but_frame_capture_keeps_them (__main__.Controls.test_tree_capture_avoids_pixels_but_frame_capture_keeps_them) — ValueError: max() iterable argument is empty
```

```text
$ python3 tests/ui_bundle_disk_test.py
UI upload evidence invalid: [Errno 2] No such file or directory: '/var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/ui-bundle-disk-8yxuueup/serial.txt.evidence/route.json' — F
test_stopped_disk_fallback_and_refusals (__main__.BundleDisk.test_stopped_disk_fallback_and_refusals) — AssertionError: 1 != 0
```

```text
$ python3 tests/ui_control_watchdogs_test.py
test_peer_inventory_and_ten_second_watchdogs (__main__.ControlWatchdogs.test_peer_inventory_and_ten_second_watchdogs) — AssertionError: Items in the first set but not the second:
test_watchdog_durations_survive_forks (__main__.ControlWatchdogs.test_watchdog_durations_survive_forks) — AssertionError: error: function `phase` is never used
```

```text
$ python3 tests/uitest_startup_success_test.py
test_every_start_reports_one_bounded_phase_line (__main__.StartupSuccess.test_every_start_reports_one_bounded_phase_line) — AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `process` in `libbreenix`
test_startup_verdict_measurement_boundaries (__main__.StartupSuccess.test_startup_verdict_measurement_boundaries) — AssertionError: 1 != 0 : error[E0433]: failed to resolve: could not find `process` in `libbreenix`
```

```text
$ python3 tests/virtio_block_timeout_test.py
test_late_completion_only_times_out_when_wait_cannot_sleep (__main__.VirtioBlockTimeout.test_late_completion_only_times_out_when_wait_cannot_sleep) (driver='block') — ----------------------------------------------------------------------
test_late_completion_only_times_out_when_wait_cannot_sleep (__main__.VirtioBlockTimeout.test_late_completion_only_times_out_when_wait_cannot_sleep) (driver='block_mmio') — ----------------------------------------------------------------------
```

```text
$ python3 tests/vm_clock_verdict_test.py
test_suite_clock_failure_preserves_suite_verdict (__main__.VMClockVerdictTest.test_suite_clock_failure_preserves_suite_verdict) (offset=None) — AssertionError: 'PASS: SUITE time DONE passed=92 failed=0' not found in 'UTC clock FAIL: missing guest UTC epoch record\nFAIL: SUITE time DONE passed=92 failed=0 skipped=0 total=92: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48\n'
test_suite_clock_failure_preserves_suite_verdict (__main__.VMClockVerdictTest.test_suite_clock_failure_preserves_suite_verdict) (offset=-14400) — AssertionError: 'PASS: SUITE time DONE passed=92 failed=0' not found in 'UTC clock FAIL source=UEFI guest=1795852882 host=1795867282.438 offset=-14400.438s bracket=[1795867281.413,1795867282.438]\nUTC clock FAIL source=UEFI guest=1795852882 host=1795867282.438 offset=-14400.438s …
test_suite_clock_failure_preserves_suite_verdict (__main__.VMClockVerdictTest.test_suite_clock_failure_preserves_suite_verdict) (offset=3600) — AssertionError: 'PASS: SUITE time DONE passed=92 failed=0' not found in 'UTC clock FAIL source=UEFI guest=1795870882 host=1795867282.471 offset=+3599.529s bracket=[1795867281.446,1795867282.471]\nUTC clock FAIL source=UEFI guest=1795870882 host=1795867282.471 offset=+3599.529s br…
test_suite_clock_failure_preserves_suite_verdict (__main__.VMClockVerdictTest.test_suite_clock_failure_preserves_suite_verdict) (offset=0) — AssertionError: 1 != 0
```

```text
$ python3 tests/vm_suite_disk_test.py
test_stopped_written_disk_controls_exit_and_vigil_status (__main__.VmSuiteDiskTest.test_stopped_written_disk_controls_exit_and_vigil_status) (platform='parallels', outcome='pass') — AssertionError: 1 != 0 : FAIL: SUITE disk DONE passed=1 failed=0 skipped=0 total=1: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48
test_stopped_written_disk_controls_exit_and_vigil_status (__main__.VmSuiteDiskTest.test_stopped_written_disk_controls_exit_and_vigil_status) (platform='parallels', outcome='wrong-bytes') — AssertionError: 'raw disk bytes differ: /written' not found in 'FAIL: SUITE disk DONE passed=1 failed=0 skipped=0 total=1: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48\n'
test_stopped_written_disk_controls_exit_and_vigil_status (__main__.VmSuiteDiskTest.test_stopped_written_disk_controls_exit_and_vigil_status) (platform='vmware', outcome='pass') — AssertionError: 1 != 0 : FAIL: SUITE disk DONE passed=1 failed=0 skipped=0 total=1: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48
test_stopped_written_disk_controls_exit_and_vigil_status (__main__.VmSuiteDiskTest.test_stopped_written_disk_controls_exit_and_vigil_status) (platform='vmware', outcome='wrong-bytes') — AssertionError: 'raw disk bytes differ: /written' not found in 'FAIL: SUITE disk DONE passed=1 failed=0 skipped=0 total=1: memory allowance 64 differs from MEMORY_RECLAIM_ALLOWANCE_PAGES=48\n'
```

```text
$ python3 tests/wm_pointer_removal_test.py
test_manifest_capture_passes (__main__.PointerRemoval.test_manifest_capture_passes) — FileNotFoundError: [Errno 2] No such file or directory: '/var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/tmpniqj_8ba/suite-verdict.txt'
test_scorer_uses_manifest_size_instead_of_another_literal (__main__.PointerRemoval.test_scorer_uses_manifest_size_instead_of_another_literal) — FileNotFoundError: [Errno 2] No such file or directory: '/var/folders/yv/_v01qqx127j449b8bd85bblm0000gn/T/tmp41ksdokg/suite-verdict.txt'
```

```text
$ python3 tests/x86_qemu_policy_test.py
test_cli_refuses_before_store_access (__main__.X86QemuPolicyTests.test_cli_refuses_before_store_access) — AssertionError: False is not true : Missing breenix-runs; run scripts/build-host-test-tools.sh from the repository root
test_launchers_refuse_before_preparation (__main__.X86QemuPolicyTests.test_launchers_refuse_before_preparation) — AssertionError: False is not true : Missing qemu-uefi; run scripts/build-host-test-tools.sh from the repository root
```

```text
$ cargo test --test block_request_lifetime_structure
driver_guard_wedge_call_population_is_pinned — thread 'driver_guard_wedge_call_population_is_pinned' panicked at tests/block_request_lifetime_structure.rs:812:5: assertion `left == right` failed: guard wedge-call census changed across 60 discovered driver Rust files
driver_completion_wait_population_is_pinned — thread 'driver_completion_wait_population_is_pinned' panicked at tests/block_request_lifetime_structure.rs:305:5: assertion `left == right` failed: completion-wait census changed across 60 discovered driver Rust files: 0 interruptible + 8 uninterruptible
every_wedged_driver_gate_refuses_inside_lock — thread 'every_wedged_driver_gate_refuses_inside_lock' panicked at tests/block_request_lifetime_structure.rs:842:5: driver gate-poison validation failed: kernel/src/drivers/virtio/block.rs: gate BlockRequestGate has a wedge path but lock() never reads wedged; kernel/src/drivers/vi…
```

```text
$ cargo test --test breengel_gpu_only
png_encoder_is_unreachable_from_upload_capable_crates — thread 'png_encoder_is_unreachable_from_upload_capable_crates' panicked at tests/breengel_gpu_only.rs:344:9: userspace/programs: PNG encoder reachable through /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/../../libs/libuitest/Cargo.toml
production_dependencies_and_upload_sites_are_gpu_only — thread 'production_dependencies_and_upload_sites_are_gpu_only' panicked at tests/breengel_gpu_only.rs:261:5: gpu-raster enforcement; gpu-apps/gpu-display consumers still require migration:
```

```text
$ cargo test --test bwm_input_backlog_structure
a_slow_client_receives_discrete_events_in_order_and_motion_keeps_barriers — thread 'a_slow_client_receives_discrete_events_in_order_and_motion_keeps_barriers' panicked at tests/bwm_input_backlog_structure.rs:25:9: assertion failed: ops.contains("take_while(|e| w.ring.try_push(*e))")
close_survives_overflow_and_retries_until_the_client_drains — thread 'close_survives_overflow_and_retries_until_the_client_drains' panicked at tests/bwm_input_backlog_structure.rs:25:9: assertion failed: ops.contains("take_while(|e| w.ring.try_push(*e))")
```

```text
$ cargo test --test context_restore_structure
inline_schedule_trampoline_retains_the_redundant_elr_guard — thread 'inline_schedule_trampoline_retains_the_redundant_elr_guard' panicked at tests/context_restore_structure.rs:4643:5: assertion `left == right` failed
fatal_exception_reports_never_take_blocking_scheduler_accessors — thread 'fatal_exception_reports_never_take_blocking_scheduler_accessors' panicked at tests/context_restore_structure.rs:6029:5: assertion `left == right` failed
fatal_scheduler_census_m_a_rejects_blocking_call_at_fixed_site — thread 'fatal_scheduler_census_m_a_rejects_blocking_call_at_fixed_site' panicked at tests/context_restore_structure.rs:6064:5: assertion `left == right` failed
fatal_scheduler_census_m_b_rejects_blocking_call_in_direct_fatal_callee — thread 'fatal_scheduler_census_m_b_rejects_blocking_call_in_direct_fatal_callee' panicked at tests/context_restore_structure.rs:6098:5: assertion `left == right` failed
fatal_scheduler_census_m_e_rejects_blocking_call_in_transitive_callee — thread 'fatal_scheduler_census_m_e_rejects_blocking_call_in_transitive_callee' panicked at tests/context_restore_structure.rs:6148:5: assertion `left == right` failed
```

```text
$ cargo test --test exec_lock_order_structure
exec_smoke_is_wired_into_both_boot_paths — thread 'exec_smoke_is_wired_into_both_boot_paths' panicked at tests/exec_lock_order_structure.rs:1848:6: T7 validation: "init main must call run_exec_smoke exactly once per architecture, found 0"
negative_sys_execv_with_frame_apply_before_drop_is_rejected — thread 'negative_sys_execv_with_frame_apply_before_drop_is_rejected' panicked at tests/exec_lock_order_structure.rs:2084:5: assertion `left != right` failed: drop/apply swap mutation applied
negative_sys_execv_with_frame_missing_drop_is_rejected — thread 'negative_sys_execv_with_frame_missing_drop_is_rejected' panicked at tests/exec_lock_order_structure.rs:2096:5: assertion `left != right` failed: drop deletion mutation applied
```

```text
$ cargo test --test exec_segments
staged_programs_load_the_same_bytes_as_the_whole_file_copy — thread 'staged_programs_load_the_same_bytes_as_the_whole_file_copy' panicked at tests/exec_segments.rs:606:33: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/x86_64-breenix/release is missing: build userspace for x86_64 first
padded_exec_helper_reads_its_padding — thread 'padded_exec_helper_reads_its_padding' panicked at tests/exec_segments.rs:645:29: /Users/wrb/fun/code/breenix.worktrees/fx/host-green/userspace/programs/target/aarch64-breenix/release/processes-exec_test is missing: build aarch64 userspace first
```

```text
$ cargo test --test fs_backend_boundary_structure
ext2_references_outside_ext2_stay_under_ceiling — thread 'ext2_references_outside_ext2_stay_under_ceiling' panicked at tests/fs_backend_boundary_structure.rs:208:5: ext2 references outside fs/ext2: 1 lines (ceiling 0)
boot_mounts_probe_by_magic — thread 'boot_mounts_probe_by_magic' panicked at tests/fs_backend_boundary_structure.rs:1014:5: assertion failed: declarations.contains("filesystems! { ext2 }")
```

```text
$ cargo test --test green_program_envelope_structure
aarch64_tty_oracle_runs_with_exactly_one_persistent_background_process — thread 'aarch64_tty_oracle_runs_with_exactly_one_persistent_background_process' panicked at tests/green_program_envelope_structure.rs:215:5: never reached a aarch64-gated call to run_tty_oracle(); main()'s call sequence changed shape enough that this census can no longer find its…
item1_mutation_proof — thread 'item1_mutation_proof' panicked at tests/green_program_envelope_structure.rs:215:5: never reached a aarch64-gated call to run_tty_oracle(); main()'s call sequence changed shape enough that this census can no longer find its own stop marker
item5_mutation_proof — thread 'item5_mutation_proof' panicked at tests/green_program_envelope_structure.rs:942:5: assertion `left == right` failed: sanity: baseline must match the live #[test] above
x86_tty_oracle_runs_with_no_persistent_background_process — thread 'x86_tty_oracle_runs_with_no_persistent_background_process' panicked at tests/green_program_envelope_structure.rs:215:5: never reached a x86_64-gated call to run_tty_oracle(); main()'s call sequence changed shape enough that this census can no longer find its own stop mark…
x86_syscall_dispatch_enosys_stubs_are_exactly_gettime — thread 'x86_syscall_dispatch_enosys_stubs_are_exactly_gettime' panicked at tests/green_program_envelope_structure.rs:640:5: assertion `left == right` failed: x86's ENOSYS-stub syscall set changed from [GetTime] to ["FbDraw", "FbInfo", "FbMmap", "GetTime"]. This is the exact axis …
```

```text
$ cargo test --test gt710_c2_test
c3_pll_coefficients_and_lock_before_source_at_the_three_authorized_targets — thread 'c3_pll_coefficients_and_lock_before_source_at_the_three_authorized_targets' panicked at tests/gt710_c2_test.rs:335:81: called `Result::unwrap()` on an `Err` value: NotPresent
coefficients_match_original_nouveau_for_both_targets — thread 'coefficients_match_original_nouveau_for_both_targets' panicked at tests/gt710_c2_test.rs:13:85: called `Result::unwrap()` on an `Err` value: NotPresent
```

```text
$ cargo test --test gt710_modeset_test
captured_sink_uses_preferred_raster_and_exact_fractional_pll — thread 'captured_sink_uses_preferred_raster_and_exact_fractional_pll' panicked at tests/gt710_modeset_test.rs:463:5: assertion `left == right` failed: the established 75 Hz timing must be decoded exactly once
captured_sink_selects_preferred_detailed_timing_despite_faster_established_mode — thread 'captured_sink_selects_preferred_detailed_timing_despite_faster_established_mode' panicked at tests/gt710_modeset_test.rs:454:5: assertion failed: modes.contains(&dmt_75())
```

```text
$ cargo test --test init_desktop_structure
supervised_bwm_forwards_its_startup_banner — thread 'supervised_bwm_forwards_its_startup_banner' panicked at tests/init_desktop_structure.rs:32:5: assertion failed: forwarding.contains("line.starts_with(b\"[bwm] Breenix Window Manager starting\")")
supervised_bwm_forwards_measured_check_costs — thread 'supervised_bwm_forwards_measured_check_costs' panicked at tests/init_desktop_structure.rs:24:5: assertion failed: forwarding.contains("line.starts_with(b\"VALUE bwm-check-us \")")
supervised_desktop_errors_are_not_hidden_by_stdout_filtering — thread 'supervised_desktop_errors_are_not_hidden_by_stdout_filtering' panicked at tests/init_desktop_structure.rs:42:9: missing [bwm] ERROR:
desktop_is_shared_and_does_not_start_gettys — thread 'desktop_is_shared_and_does_not_start_gettys' panicked at tests/init_desktop_structure.rs:10:5: assertion failed: !desktop.contains("cfg(target_arch")
```

```text
$ cargo test --test input_replay_worker
mailbox_keeps_scheduler_queries_lock_free_and_serializes_transactions — thread 'mailbox_keeps_scheduler_queries_lock_free_and_serializes_transactions' panicked at tests/input_replay_worker.rs:159:48: called `Result::unwrap_err()` on an `Ok` value: Receipt { calls: 2, posted: 4, ring: 4 }
sigkill_diagnostic_does_not_wait_for_worker_snapshot — thread 'sigkill_diagnostic_does_not_wait_for_worker_snapshot' panicked at tests/input_replay_worker.rs:76:30: diagnostic sink must not block: "WouldBlock"
```

```text
$ cargo test --test kernel_build_test
test_kernel_builds — error[E0432]: unresolved import `super::clock::perf`
test_kernel_builds_with_testing_feature — error[E0432]: unresolved import `super::clock::perf`
kernel_build::aarch64_bas_digest_bound_to_build_host — thread 'kernel_build::aarch64_bas_digest_bound_to_build_host' panicked at tests/kernel_build_test.rs:311:9: cd "/Users/wrb/fun/code/breenix.worktrees/fx/host-green" && env -u RUSTFLAGS BREENIX_KERNEL_ASSEMBLER="bas" CARGO_BUILD_JOBS="4" CARGO_ENCODED_RUSTFLAGS="-Dwarnings\u{1f}-C…
```

```text
$ cargo test --test loopback_pump_structure
pinned_hold_credits_deliver_once_on_the_home_cpu — thread 'pinned_hold_credits_deliver_once_on_the_home_cpu' panicked at tests/loopback_pump_structure.rs:4507:5: host probe compile: error[E0433]: failed to resolve: use of unresolved module or unlinked crate `rq`
forced_stalled_home_retention — thread 'forced_stalled_home_retention' panicked at tests/loopback_pump_structure.rs:4507:5: host probe compile: error[E0433]: failed to resolve: use of unresolved module or unlinked crate `rq`
forced_offline_home_declines_retention — thread 'forced_offline_home_declines_retention' panicked at tests/loopback_pump_structure.rs:4507:5: host probe compile: error[E0433]: failed to resolve: use of unresolved module or unlinked crate `rq`
```

```text
$ cargo test --test sdk_isolation
test_home_roots_and_bare_tildes_are_not_paths (__main__.LocalPathScanTests.test_home_roots_and_bare_tildes_are_not_paths) (home='~') — ModuleNotFoundError: No module named 'userspace_generation'
test_home_roots_and_bare_tildes_are_not_paths (__main__.LocalPathScanTests.test_home_roots_and_bare_tildes_are_not_paths) (home='/root') — ModuleNotFoundError: No module named 'userspace_generation'
test_home_roots_and_bare_tildes_are_not_paths (__main__.LocalPathScanTests.test_home_roots_and_bare_tildes_are_not_paths) (home='/Users/') — ModuleNotFoundError: No module named 'userspace_generation'
test_home_roots_and_bare_tildes_are_not_paths (__main__.LocalPathScanTests.test_home_roots_and_bare_tildes_are_not_paths) (home='/home/') — ModuleNotFoundError: No module named 'userspace_generation'
test_library_code_text_fails_in_the_rlibs (__main__.LocalPathScanTests.test_library_code_text_fails_in_the_rlibs) — ModuleNotFoundError: No module named 'userspace_generation'
test_library_text_fails_anywhere_else (__main__.LocalPathScanTests.test_library_text_fails_anywhere_else) — ModuleNotFoundError: No module named 'userspace_generation'
test_library_text_passes_in_the_sysroot_rlibs (__main__.LocalPathScanTests.test_library_text_passes_in_the_sysroot_rlibs) — ModuleNotFoundError: No module named 'userspace_generation'
test_other_home_paths_fail_in_the_rlibs (__main__.LocalPathScanTests.test_other_home_paths_fail_in_the_rlibs) — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='bin/driver', home='~') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='share/vendor/account.rs', home='~') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='lib/rust/lib/rustlib/x86_64-breenix/lib/libleak-0.rlib', home='~') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='bin/driver', home='~') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='share/vendor/account.rs', home='~') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='lib/rust/lib/rustlib/x86_64-breenix/lib/libleak-0.rlib', home='~') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='bin/driver', home='/root') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='share/vendor/account.rs', home='/root') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='lib/rust/lib/rustlib/x86_64-breenix/lib/libleak-0.rlib', home='/root') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='bin/driver', home='/Users/') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='share/vendor/account.rs', home='/Users/') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='lib/rust/lib/rustlib/x86_64-breenix/lib/libleak-0.rlib', home='/Users/') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='bin/driver', home='/home/') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='share/vendor/account.rs', home='/home/') — ModuleNotFoundError: No module named 'userspace_generation'
test_real_home_paths_fail_in_sources_drivers_and_rlibs (__main__.LocalPathScanTests.test_real_home_paths_fail_in_sources_drivers_and_rlibs) (file='lib/rust/lib/rustlib/x86_64-breenix/lib/libleak-0.rlib', home='/home/') — ModuleNotFoundError: No module named 'userspace_generation'
sdk_host_tools — thread 'sdk_host_tools' panicked at tests/sdk_isolation.rs:138:9: sdk/tests/build_root_test.py failed
only_the_sdk_suite_reaches_the_sdk — thread 'only_the_sdk_suite_reaches_the_sdk' panicked at tests/sdk_isolation.rs:120:5: files outside the SDK suite reach the SDK:
```

```text
$ cargo test --test service_logs_recovery
ring_overrun_is_reported — thread 'ring_overrun_is_reported' panicked at tests/service_logs_recovery.rs:11:105: called `Result::unwrap()` on an `Err` value: Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
recovers_unpublished_append_and_keeps_stopped_records — thread 'recovers_unpublished_append_and_keeps_stopped_records' panicked at tests/service_logs_recovery.rs:11:105: called `Result::unwrap()` on an `Err` value: Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
recovers_interrupted_rotation — thread 'recovers_interrupted_rotation' panicked at tests/service_logs_recovery.rs:11:105: called `Result::unwrap()` on an `Err` value: Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
truncates_torn_line — thread 'truncates_torn_line' panicked at tests/service_logs_recovery.rs:11:105: called `Result::unwrap()` on an `Err` value: Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
external_log_changes_do_not_strand_the_cursor — thread 'external_log_changes_do_not_strand_the_cursor' panicked at tests/service_logs_recovery.rs:11:105: called `Result::unwrap()` on an `Err` value: Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
failed_cursor_publish_rolls_back_real_rotation_and_restores_partial_input — thread 'failed_cursor_publish_rolls_back_real_rotation_and_restores_partial_input' panicked at tests/service_logs_recovery.rs:11:105: called `Result::unwrap()` on an `Err` value: Os { code: 1, kind: PermissionDenied, message: "Operation not permitted" }
```

```text
$ cargo test --test strand_handoff_structure
injection_stimulus_default_is_idle_gated_and_live_widening_is_cfg_only — thread 'injection_stimulus_default_is_idle_gated_and_live_widening_is_cfg_only' panicked at tests/strand_handoff_structure.rs:1927:5: injection gate reads this CPU's idle_thread
strand_handoff_structure_is_pinned_without_line_numbers — thread 'strand_handoff_structure_is_pinned_without_line_numbers' panicked at tests/strand_handoff_structure.rs:283:28: missing source anchor if sched_ptr.is_null()
```

```text
$ cargo test --test suite_manifests
metal_stream_is_independent_and_resolves_its_measures — thread 'metal_stream_is_independent_and_resolves_its_measures' panicked at tests/suite_manifests.rs:1864:5: assertion `left == right` failed
suites_using_time_or_concurrency_require_timing_metadata — thread 'suites_using_time_or_concurrency_require_timing_metadata' panicked at tests/suite_manifests.rs:1516:13: assertion `left == right` failed: filesystem: cases use clocks or concurrency; set timingSensitive=true to classify this workload
suite_manifests_match_their_binaries — thread 'suite_manifests_match_their_binaries' panicked at tests/suite_manifests.rs:1083:5: suite manifest problems:
```

```text
$ cargo test --test teardown_structure
a_fatal_el1_redirect_cannot_abandon_its_scheduler_guard — thread 'a_fatal_el1_redirect_cannot_abandon_its_scheduler_guard' panicked at tests/teardown_structure.rs:1216:49: an EL1 fault on the scheduler's owner CPU cannot return to idle with the guard stranded
external_schedule_from_kernel_calls_keep_reclamation_off_blocked_handoffs — thread 'external_schedule_from_kernel_calls_keep_reclamation_off_blocked_handoffs' panicked at tests/teardown_structure.rs:14839:5: assertion `left == right` failed
box_leak_box_new_census_is_empty_and_nonvacuous — thread 'box_leak_box_new_census_is_empty_and_nonvacuous' panicked at tests/teardown_structure.rs:14223:67: Box::leak censuses: "Box::leak companion census changed\n+ kernel/src/gpu/gk208/production.rs :: fn publish_outcome  (1 occurrences, expected none)"
rust_fork_library_paths_are_overrideable_in_both_builders — thread 'rust_fork_library_paths_are_overrideable_in_both_builders' panicked at tests/teardown_structure.rs:13833:5: assertion `left == right` failed
console_cursor_state_is_not_scheduler_thread_state — thread 'console_cursor_state_is_not_scheduler_thread_state' panicked at tests/teardown_structure.rs:18064:5: assertion failed: validate_opaque_thread_state_stores(&fixture).is_ok()
keyed_row_lookups_go_through_the_tombstone_predicates — thread 'keyed_row_lookups_go_through_the_tombstone_predicates' panicked at tests/teardown_structure.rs:9265:5: raw keyed process-row lookup census changed
drop_body_static_locks_are_irqsafe_by_derived_census — thread 'drop_body_static_locks_are_irqsafe_by_derived_census' panicked at tests/teardown_structure.rs:14572:36: kernel/src/fs/breenfs/vfs.rs: impl Drop for WritableOwner::fn drop locks WRITABLE_OWNERS, declared as non-irqsave Mutex<Vec<usize>>
v3_structural_closures_are_exact — thread 'v3_structural_closures_are_exact' panicked at tests/teardown_structure.rs:9937:5: the P0 blocking-primitive inventory changed
deliberately_broken_variants_fail_the_ratchet — thread 'deliberately_broken_variants_fail_the_ratchet' panicked at tests/teardown_structure.rs:11562:5: assertion failed: validate_blocked_state_publications(&qualified_comparison).is_ok()
```

```text
$ cargo test --test ttbr0_shadow_reconciliation_structure
the_asid_tag_is_constructed_in_one_place — thread 'the_asid_tag_is_constructed_in_one_place' panicked at tests/ttbr0_shadow_reconciliation_structure.rs:2596:5: these sites build an ASID field themselves instead of calling `bind_process_root`, so the ASID they install is not one the allocator gave that address space: [
every_shadow_publish_has_an_accounted_asid — thread 'every_shadow_publish_has_an_accounted_asid' panicked at tests/ttbr0_shadow_reconciliation_structure.rs:106:5: find closing brace for evidence_modes
```

```text
$ cargo test --test tty_irq_pm_structure
every_tty_input_irq_handler_is_free_of_a_blocking_acquisition — thread 'every_tty_input_irq_handler_is_free_of_a_blocking_acquisition' panicked at tests/tty_irq_pm_structure.rs:691:50: #821 rule 6: "found 2 input entries; this rule was written against at least 4, and a census that fell below that is a rule that stopped looking"
deliberately_broken_copies_redden_the_rules — thread 'deliberately_broken_copies_redden_the_rules' panicked at tests/tty_irq_pm_structure.rs:790:41: control: rule 6 is green: "found 2 input entries; this rule was written against at least 4, and a census that fell below that is a rule that stopped looking"
```

## Decisions and remaining work

### Behavior decisions

- **ARM64 reclamation at a scheduler handoff.** Decide which handoffs must run reclamation before switching. `waitqueue::switch_while_blocked` deliberately skips reclamation after publishing its blocked continuation. The completion wait still runs it, and the regular scheduler wrapper also records a trace event between reclamation and dispatch. The check needs the intended contract for each role.
- **Static locks in drop paths.** Decide whether the `WritableOwner` and `FileLocks` registry operations can run on any IRQ-sensitive drop path. The census finds their current bare mutexes. Changing lock type and IRQ masking requires a custody and lock-order decision.
- **Reparenting across retained tombstones.** Decide whether the ancestor walk may use a retained tombstone’s parent link while skipping it as a reaper. The raw lookup in `reparent_children_to_init` currently sees that link, while using the usual live-row predicate would end that ancestry walk.
- **Lifetime of the GT710 clock failure string.** Decide how the error text should be retained across clock initialization attempts. The allocation identified by the `Box::leak` check is real. The census still rejects it.
- **Suite setup failures before the case table starts.** Decide where setup panics, explicit exit and diagnostics belong in the BreenGL, console and GPU suites. The manifest check requires observable suite outcomes. Its setup guard still fires. The case-observer DSL diagnostics also need independent parser work.
- **Suite and tool artifact inputs.** The reference-link allocation probe and E6 runtime and ABI probes require staged input directories or libraries. The no-argument results remain visible so these are tracked as prerequisite gaps.

Other red targets in the tables still need investigation. Exit codes alone cannot distinguish regressions from outdated harnesses or missing local inputs.

### Reproduced failures exposed by the host fixture repairs

- **Block-cache allocation on the ext2 FIFO path.** The repaired IPC fixture compiles. Its allocator check still aborts. An isolated debugger run of `allocation::ext2_fifo_oom_precedes_disk_changes` with an allocation budget of six reached `BufferCache::finish` and its infallible `Arc::new` when reading the inode bitmap. Decide how cache entry, LRU and snapshot allocations should degrade under memory pressure before changing the shared block-cache path. This leaves the FIFO OOM check intact.
- **Guskit host dispatch.** The UI fixture gets through the demo source checks and aborts with SIGSYS in the native Guskit test executable. The passive-input test is also reported as failed. The host runtime boundary needs investigation. The isolated canvas redraw check also failed to resolve its `session_dialog` module in the second inventory.
- **BreenFS corrupt-image wall-clock limit.** The baseline command took 177.04 seconds and the intermediate rerun took 62.06 seconds against the existing 60-second limit. The check passed in 44.37 seconds after the fill-interface merge.

### E2.4x report

The reported dispatch-strand census, filesystem boundary, quiet console and bterm host checks passed after fixture updates. Four teardown cases still fail under the scheduler, custody, ancestry and GT710 decisions above. The suite manifest's timing and metal-stream cases pass. The suite manifest's binary-to-case check still reports the setup and parser faults above.

The remaining host-check work is tracked in [#3314](https://github.com/ryanbreen/breenix/issues/3314).
