# DEV-115 host-check baseline, 2026-11-30

Lane B ran `scripts/host-checks.py run --jobs 10` once in a fresh worktree at
origin/main `75bcc40e3d89e5652b3989973ab5dfa233c28212` after staging the pinned Rust input.
The run started at 04:58 ET and finished at 05:29 ET on Darwin 27.0.0 ARM64 with nightly
Rust 1.90.0 (706f244db) and Python 3.15.2.

Of 1,405 counted commands, 1,259 passed, 131 failed and 15 skipped. The uncounted root
preparation build passed. No commands reached the runner timeout. The PATH guard recorded
zero refusals and no check process groups remained. Both production kernel profiles built.
The baseline report with skip reasons is `target/host-checks/dev115/baseline-report.md` and
the command records and logs are in `target/host-checks/results/`.

The clusters follow the [November 28 fix plan](host-checks-fix-plan-20261128.md) and use
the failed case and first diagnostic. Lane A owns the 19 storage-only commands and
the BreenFS case inside the shared teardown command. Some commands fail in multiple places.

| Cluster | Lane | Failed commands | Cause |
| --- | --- | ---: | --- |
| `ST-A-BLOCK-HARNESS` | A | 4 | AHCI and virtio completion fixtures still model the old admission tokens, source shapes or queue layout. |
| `CD-A-BLOCK-PROBE` | A | 1 | The block-fence injection profile uses device methods on the device vector. |
| `ST-A-BREENFS-COMMIT` | A | 4 | Commit and freeze checks pin replaced loops, park admission predicates or disassembly symbols. |
| `ST-A-FILE-MAP` | A | 2 | The page-cache fixture and mapping custody census still expect older file-map publication interfaces. |
| `ST-A-VFS-BOUNDARIES` | A | 4 | Ext2 and VFS structural guards disagree with current VFS dispatch or syscall/block admission paths. |
| `A-BREENFS-FIXTURES` | A | 2 | The corruption fixture exceeded its wall-clock limit and the free-count fixture failed parsing its report. |
| `IN-A-PYTEST` | A | 1 | The BreenFS image check requires pytest in the active Python installation. |
| `ST-PROCESS-LIFECYCLE` | B | 4 | E1-13 made row and signal initialization fallible, and E1-13b/c changed exit lists, spawn reservations and the fixture-facing manager APIs. |
| `ST-MADVISE-ORDER` | B | 1 | E2.8 moved address-space access into the helper and removed its thread argument. The preflight/discard contract remains. |
| `ST-BLOCKING-FD` | B | 4 | The descriptor census lacks the fallible scratch allocator. The console check also pins the old slot reservation. |
| `ST-PARK-CENSUS` | B | 1 | The park census detects changed wait and IRQ baseline paths and needs path-by-path review. |
| `ST-TEARDOWN-CENSUS` | A / B | 1 | The futex table uses reserved ordered indexes after #3346. The separate leak census sees BreenFS host-only pool constructors. |
| `CD-SYNC-LOCK-INVENTORY` | B | 1 | The lock census finds a raw packet pool lock and a pipe witness referring to its raw backing type. |
| `ST-INPUT-AUTHORITY` | B | 1 | The supervisor startup target moved its Ready publication into the queue_ready helper. |
| `CD-VNET-LOCKS` | B | 2 | The IRQ-restore and loopback claim checks see changed production lock and packet custody routes. |
| `ST-GPU-DISPLAY-RESTORE` | B | 4 | The shared display restore fixture still extracts the former typed SetMode path. |
| `ST-GPU-SOURCE-COPIES` | B | 53 | GPU/GK208 source slices use stand-ins that lack newer modules, types, methods and fallible construction paths. |
| `ST-GPU-TEXT-PINS` | B | 10 | GPU checks match source markers or record shapes that changed. |
| `DEC-GPU-MODE-CATALOGUE` | B | 1 | The mode guard requires an owned Vec where the built-in panel catalogue now uses Cow. |
| `DEC-GPU-HEAP-BASELINE` | B | 1 | The heap boundary fixture expects the earlier allocation comparison to hold. |
| `ST-GPU-READBACK-ORACLE` | B | 1 | The readback-only guard includes a neighboring diagnostic text allocation. |
| `DEC-ENCODER-REACH` | B | 1 | The installed Gus Kit save route reaches an encoder beyond DEV-60(7)’s suite allowance. |
| `ST-UI-TEXT-PINS` | B | 2 | Source markers in desktop or input producer fixtures no longer match. |
| `ST-UI-SOURCE-COPIES` | B | 2 | UI and suite excerpts no longer compile against their private fixtures. |
| `ST-LAUNCHER-FIXTURES` | B / shared | 1 | Launcher checks expect previous script forms, case opt-ins or published inputs. |
| `ST-CORE-SOURCE-COPIES` | B | 3 | Core production excerpts have dependencies absent from their host fixtures. |
| `ST-ROOT-KERNEL-CENSUS` | B | 1 | Structural guards pin previous kernel source and call shapes. |
| `ST-ARM64-LINK-FIXTURE` | B | 1 | The ARM64 assembler fixture lacks the assembly entry’s new aarch64_user_work call target. |
| `IN-ARTIFACTS` | B | 1 | The check refers to a staged input that is absent from the fresh worktree. |
| `ST-PY-IMPORT-PATH` | B | 1 | Host fixture import paths differ from the runner’s entry point. |
| `ST-TOOLCHAIN-HARNESS` | B | 3 | Toolchain fixtures expect staging paths or recorded inputs from older build phases. |
| `ST-RESTARTABLE-FAULT-ORACLE` | B | 1 | The x86 signal frame check sees a changed xstate export or usercopy boundary. |
| `ST-SUITE-RESULTS` | B | 3 | Tests extract older suite result, observed teardown and failure panel producers. |
| `ST-TOOLCHAIN-SIGNATURE` | B | 1 | ELF parity fixtures compare mixed digest value types. |
| `ST-MODULE-PATH-PARSER` | B | 1 | The source path scanner rejects a nonliteral module path match. |
| `CD-RUSTFMT-DRIFT` | B | 1 | The teardown provider differs from the required rustfmt output. |
| `ST-A-PROCFS-LOOKUP` | A | 1 | The procfs excerpt no longer provides lookup_pid_relative. |
| `CD-X86-FAULT-PROFILES` | B | 3 | Three x86 mutation profiles still reference the unavailable test_exit_qemu function. |
| `CD-ARM64-LR-MUTATION` | B | 1 | The LR-poison profile still passes a Dispatch handle to a helper that takes Scheduler. |

## Failed commands

### ST-A-BLOCK-HARNESS

- `python-tests:tests/ahci_completion_ring_test.py`. `AssertionError: 'f55d0d9c5f7c74f57418568df795bfdc1ed2ea752fd3e58a8846d45aaa877acc' != 'a500a16c4bc815b32e545a08b06e6ebfb9dee8a7358411cb29dde940fc5e8ee1'`
- `python-tests:tests/ahci_completion_timeout_test.py`. `error[E0609]: no field wait_by on type &CmdToken`
- `python-tests:tests/virtio_blk_mmio_driver_test.py`. `error[E0425]: cannot find value WAITER_NO_MEMORY in this scope`
- `python-tests:tests/virtio_read_context_test.py`. `error[E0425]: cannot find value WAITER_NO_MEMORY in this scope`

### CD-A-BLOCK-PROBE

- `kernel-x86:block_fence_inject`. `error[E0599]: no method named hardware_disk found for reference &alloc::vec::Vec<alloc::boxed::Box<dyn block::BlockDevice>> in the current scope`

### ST-A-BREENFS-COMMIT

- `python-tests:tests/arm64_breenfs_boot_stack_test.py`. `ValueError: expected one symbol for Transaction$LT$S$GT$::fork_restartable::, got 0`
- `python-tests:tests/breenfs_commit_preemption_test.py`. `AssertionError: Regex didn't match: 'for\\ ino\\ in\\ touched\\s*\\{\\s*preemption_point\\(\\);'`
- `python-tests:tests/breenfs_mount_lock_test.py`. `AssertionError: 'baseline_irqs_masked.store(cfg!(target_arch = "x86_64"), Ordering::Relaxed)'`
- `python-tests:tests/breenfs_wait_retry_test.py`. `error[E0599]: no function or associated item named with_static_resident found for struct BufferCache in the current scope`

### ST-A-FILE-MAP

- `python-tests:tests/file_map_orphan_cache_test.py`. `error[E0599]: no method named has_pending found for struct Registry in the current scope`
- `rust-host-crates:tools/regular-read-host-tests`. `panicked at tests/mmap_text_busy_order.rs:44:5: file_mapping returns only the VNode and a snapshot of write access, not the open description`

### ST-A-VFS-BOUNDARIES

- `python-tests:tests/ext2_mount_data_io_test.py`. `ImportError: cannot import name 'production' from 'ext2_create_io_test' (tests/ext2_create_io_test.py)`
- `rust-root-tests:ext2_lock_structure`. `panicked at tests/ext2_lock_structure.rs:776:5: unexpected message: x86 syscall entry no longer records an IRQ-masked baseline: every x86 syscall runs with IF=0 (syscall/entry.asm's cli), so the park path is unreachable…`
- `rust-root-tests:fs_backend_boundary_structure`. `panicked at tests/fs_backend_boundary_structure.rs:91:9: open/access must use resize`
- `rust-root-tests:fs_fault_production_clean`. `panicked at tests/fs_fault_production_clean.rs:70:5: a reference to the fault-injection leg is unguarded or sits in a hot path:`

### A-BREENFS-FIXTURES

- `python-tests:tests/breenfs_corrupt_fixture_test.py`. `AssertionError: 122.12713216617703 not less than 60`
- `python-tests:tests/free_count_differential_test.py`. `IndexError: list index out of range`

### IN-A-PYTEST

- `python-tests:tests/breenfs_root_image_test.py`. `/opt/homebrew/opt/python@3.15/bin/python3.15: No module named pytest`

### ST-PROCESS-LIFECYCLE

- `python-tests:tests/process_group_host.py`. `ValueError: substring not found`
- `rust-root-tests:bwm_shutdown`. `panicked at tests/bwm_shutdown.rs:92:60: called Option::unwrap() on a None value`
- `rust-root-tests:context_restore_structure`. `panicked at tests/context_restore_structure.rs:3630:5: assertion left == right failed`
- `rust-root-tests:fork_lock_order_structure`. `panicked at tests/fork_lock_order_structure.rs:387:5: assertion left != right failed: mutation did not apply (original call site)`

### ST-MADVISE-ORDER

- `rust-host-crates:tools/kmem-host-tests`. `panicked at tests/e1_12_publication.rs:94:41: sys_madvise: no dontneed_pass(thread,start,end,Pass::Check)`

### ST-BLOCKING-FD

- `rust-root-tests:blocking_fd_eagain_structure`. `panicked at tests/blocking_fd_eagain_structure.rs:545:45: live prepared wait: "unrecognized called route zeroed"`
- `rust-root-tests:console_read_structure`. `panicked at tests/console_read_structure.rs:94:5: assertion failed: tty.contains("process.fd_table.reserve_slot()")`
- `rust-root-tests:pipe_fifo_blocking_structure`. `panicked at tests/pipe_fifo_blocking_structure.rs:918:5: assertion failed: query.contains("Arc::ptr_eq(&buffer,other)")`
- `rust-root-tests:unix_stream_blocking_structure`. `panicked at tests/blocking_fd_eagain_structure.rs:493:45: revocation-aware read route: "unrecognized called route zeroed"`

### ST-PARK-CENSUS

- `rust-root-tests:park_contract_structure`. `panicked at tests/park_contract_structure.rs:376:5: task-context waits that publish a blocked state and then halt as the current thread:`

### ST-TEARDOWN-CENSUS

- `rust-root-tests:teardown_structure`. `panicked at tests/teardown_structure.rs:14361:67: Box::leak censuses: "Box::leak companion census changed\n+ kernel/src/fs/breenfs/dirty_pool.rs :: impl DirtyPool::#[cfg(test)] fn for_mount  (1 occurrences, expected non…`

### CD-SYNC-LOCK-INVENTORY

- `rust-root-tests:sync_lock_types_structure`. `panicked at tests/sync_lock_types_structure.rs:293:5: raw spin::Mutex or spin::RwLock outside kernel/src/sync/ in files not on the allowlist (use sync::SpinLock, IrqSpinLock, SleepLock or SleepRwLock):`

### ST-INPUT-AUTHORITY

- `rust-root-tests:ui_input_authority`. `panicked at tests/ui_input_authority.rs:76:47: called Option::unwrap() on a None value`

### CD-VNET-LOCKS

- `rust-root-tests:loopback_pump_structure`. `panicked at tests/loopback_pump_structure.rs:1693:10: accept returns a child only once its handshake has finished: "tcp_accept no longer requires a finished handshake"`
- `rust-root-tests:net_lock_structure`. `panicked at tests/net_lock_structure.rs:1050:5: assertion left == right failed`

### ST-GPU-DISPLAY-RESTORE

- `python-tests:tests/breengel_console_observation_test.py`. `ValueError: substring not found`
- `python-tests:tests/breengel_scale2_ownership_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_display_restore_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_owner_mode_restore_test.py`. `ValueError: substring not found`

### ST-GPU-SOURCE-COPIES

- `python-tests:tests/console_binding_fence_test.py`. `error[E0599]: no method named hold_scanout found for mutable reference &mut Core in the current scope`
- `python-tests:tests/gpu_context_creation_cleanup_test.py`. `ValueError: substring not found`
- `python-tests:tests/gpu_context_sync_lifetime_test.py`. `error[E0599]: no method named queue_retirement found for mutable reference &mut Core in the current scope`
- `python-tests:tests/gpu_dma_owner_test.py`. `error[E0433]: failed to resolve: use of unresolved module or unlinked crate gpu_abi`
- `python-tests:tests/gpu_mask_attribution_test.py`. `error[E0433]: failed to resolve: could not find serial_println in the crate root`
- `python-tests:tests/gpu_native_fence_test.py`. `error[E0599]: no method named segment_count found for struct Request in the current scope`
- `python-tests:tests/gpu_progress_readback_test.py`. `error[E0599]: no method named reserve_backlog found for mutable reference &mut Core in the current scope`
- `python-tests:tests/gpu_window_context_test.py`. `error[E0425]: cannot find value ENOMEM in this scope`
- `python-tests:tests/gt710_allocation_failure_test.py`. `error[E0425]: cannot find value count in this scope`
- `python-tests:tests/gt710_batch_progress_test.py`. `error[E0609]: no field warm_required on type &&Context`
- `python-tests:tests/gt710_blend_scratch_test.py`. `error[E0599]: no method named take found for struct Vec<()> in the current scope`
- `python-tests:tests/gt710_c1_test.py`. `error[E0425]: cannot find function run_c6 in module probe_gpu_bench`
- `python-tests:tests/gt710_c2_test.py`. `error[E0609]: no field 0 on type &Vec<(u32, u32)>`
- `python-tests:tests/gt710_ce_pause_test.py`. `error[E0433]: failed to resolve: could not find park in task`
- `python-tests:tests/gt710_console_trace_lock_test.py`. `error[E0433]: failed to resolve: could not find window in the crate root`
- `python-tests:tests/gt710_contexts_orchestration_test.py`. `error[E0425]: cannot find value EMPTY_PIXELS in this scope`
- `python-tests:tests/gt710_core_adapter_test.py`. `error[E0599]: no method named present_complete found for struct NativeChannel in the current scope`
- `python-tests:tests/gt710_core_ownership_test.py`. `error[E0433]: failed to resolve: could not find console in the crate root`
- `python-tests:tests/gt710_crc_ordering_test.py`. `error[E0061]: this function takes 2 arguments but 1 argument was supplied`
- `python-tests:tests/gt710_display_evidence_test.py`. `error[E0425]: cannot find value regs in this scope`
- `python-tests:tests/gt710_draw_orchestration_test.py`. `error[E0433]: failed to resolve: could not find gpu in the crate root`
- `python-tests:tests/gt710_frame_retirement_test.py`. `error[E0063]: missing field draw_groups in initializer of NativeChannel`
- `python-tests:tests/gt710_gr_two_channel_test.py`. `error[E0433]: failed to resolve: could not find gk208 in the crate root`
- `python-tests:tests/gt710_icons_admission_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_image_initialization_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_logical_mode_path_test.py`. `error[E0433]: failed to resolve: could not find serial_println in the crate root`
- `python-tests:tests/gt710_native_dispatch_test.py`. `error[E0599]: u32 is not an iterator`
- `python-tests:tests/gt710_native_install_test.py`. `error[E0432]: unresolved import crate::gpu::dev::Device`
- `python-tests:tests/gt710_native_update_test.py`. `error[E0433]: failed to resolve: use of unresolved module or unlinked crate gpu_abi`
- `python-tests:tests/gt710_output_perturb_test.py`. `error[E0425]: cannot find value RESIDENT_CENSUS in module tc_op`
- `python-tests:tests/gt710_present_retirement_test.py`. `error[E0609]: no field modes on type Display`
- `python-tests:tests/gt710_probe_console_test.py`. `error[E0425]: cannot find value display_modes in this scope`
- `python-tests:tests/gt710_readback_fence_wait_test.py`. `error[E0433]: failed to resolve: unresolved import`
- `python-tests:tests/gt710_reprobe_images_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_reset_retirement_test.py`. `error[E0609]: no field cpu_reading on type &Resource`
- `python-tests:tests/gt710_restart_state_test.py`. `error[E0560]: struct Monitor<'_> has no field named resident_polls`
- `python-tests:tests/gt710_retained_acceptance_test.py`. `error[E0433]: failed to resolve: use of unresolved module or unlinked crate gpu_abi`
- `python-tests:tests/gt710_runtime_upload_test.py`. `error[E0425]: cannot find function upload_slot_with in module gt710_artifacts`
- `python-tests:tests/gt710_scanout_extent_test.py`. `error[E0061]: this function takes 4 arguments but 3 arguments were supplied`
- `python-tests:tests/gt710_session_present_failure_test.py`. `error[E0433]: failed to resolve: use of unresolved module or unlinked crate gpu_abi`
- `python-tests:tests/gt710_stall_snapshot_test.py`. `error[E0308]: mismatched types`
- `python-tests:tests/gt710_submitted_receipt_test.py`. `AssertionError: 1 != 0 : error[E0061]: this function takes 2 arguments but 3 arguments were supplied`
- `python-tests:tests/gt710_trap_ack_capture_test.py`. `error[E0433]: failed to resolve: could not find gpu in the crate root`
- `python-tests:tests/gt710_upload_cost_test.py`. `error[E0609]: no field cpu_reading on type &mut Resource`
- `python-tests:tests/gt710_upload_lifetime_test.py`. `error[E0599]: no method named setup found for struct Suite in the current scope`
- `python-tests:tests/gt710_vblank_test.py`. `subprocess.CalledProcessError: Command ['taskpolicy', '-b', 'rustc', '--edition=2021', '--test', '-Dwarnings', '$TMPDIR/tmpqfvinrxp/sample.rs', '-o', '$TMPDIR/tmpqfvinrxp/sample'] returned non-zero exit status 1.`
- `python-tests:tests/gt710_window_lifetime_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_window_residency_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_worker_fence_wait_test.py`. `error[E0433]: failed to resolve: could not find park in task`
- `python-tests:tests/ns7_acceptance_test.py`. `error[E0425]: cannot find function is_member in module sequence`
- `python-tests:tests/screen_evidence_test.py`. `error[E0433]: failed to resolve: could not find CrcRequest in screen`
- `python-tests:tests/screen_lifecycle_test.py`. `error: field perturb_attempted is never read`
- `python-tests:tests/screen_supervision_test.py`. `error[E0412]: cannot find type AtomicBool in this scope`

### ST-GPU-TEXT-PINS

- `python-tests:tests/console_gpu_owner_path_test.py`. `ValueError: substring not found`
- `python-tests:tests/gpu_expect_test.py`. `AssertionError: Regex didn't match: '[A-Za-z][A-Za-z -]* \\(#[0-9A-Fa-f]{6}\\)' not found in 'Fixed stage renderer: breengel, target "fixed inputs", one passed composition/takeover-giveback tile, key 20 ms, elapsed 250 …`
- `python-tests:tests/gt710_fifo_present_test.py`. `subprocess.CalledProcessError: Command ['taskpolicy', '-b', 'rustc', '--edition=2021', '--test', '-Adead_code', '-Dwarnings', '$TMPDIR/tmpc7bk2ltu/fifo.rs', '-o', '$TMPDIR/tmpc7bk2ltu/fifo'] returned non-zero exit statu…`
- `python-tests:tests/gt710_latched_observation_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_observation_path_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_present_acceptance_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_present_test.py`. `AssertionError: '(0..1 + READBACK_BYTES / 4096).map(|i| dma.address(i))' not found in '/* fuc microcode for gf100 PGRAPH/HUB\n *\n * Copyright 2011 Red Hat Inc.\n *\n * Permission is hereby granted, free of charge, to a…`
- `python-tests:tests/gt710_reset_mode_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_runner_restore_test.py`. `ValueError: substring not found`
- `python-tests:tests/gt710_wm_fence_wait_test.py`. `AssertionError: 'let id = wait_for_completion(None, true, false,' not found in 'pub(super) fn composite_present_time(fence: u64, content_ready_ns: u64) -> Result<u64, i64> {\n    #[cfg(target_arch = "x86_64")]\n    if d…`

### DEC-GPU-MODE-CATALOGUE

- `python-tests:tests/gt710_core_modes_test.py`. `AssertionError: Regex didn't match: 'pub\\s+modes:\\s*Vec<abi::Mode>' not found in '//! GPU scanout binding, modes and the ownership stack (gpu.md section 1.7).\n//!\n//! A PRESENT is a fenced operation of the context…`

### DEC-GPU-HEAP-BASELINE

- `python-tests:tests/gt710_heap_boundary_test.py`. `AssertionError: 74866 not greater than 76462`

### ST-GPU-READBACK-ORACLE

- `rust-root-tests:gpu_observation`. `panicked at tests/gpu_observation.rs:72:9: the readback path uses try_reserve`

### DEC-ENCODER-REACH

- `rust-root-tests:breengel_gpu_only`. `panicked at tests/breengel_gpu_only.rs:402:9: userspace/programs/src/guskit/files.rs: names the PNG encoder outside a suite`

### ST-UI-TEXT-PINS

- `python-tests:tests/bwm_repeat_ledger_test.py`. `ValueError: substring not found`
- `python-tests:tests/input_outcome_query_test.py`. `ValueError: substring not found`

### ST-UI-SOURCE-COPIES

- `python-tests:tests/input_registration_test.py`. `AssertionError: 1 != 0 : error[E0425]: cannot find function register_hardware_devices in this scope`
- `python-tests:tests/x86_stage_control_test.py`. `error[E0425]: cannot find value oom in this scope`

### ST-LAUNCHER-FIXTURES

- `python-tests:tests/boot_progress_test.py`. `AssertionError: ['userspace/programs/src/suite_network_shares.rs'] is not false : userspace/programs/src/suite_network_shares.rs`

### ST-CORE-SOURCE-COPIES

- `python-tests:tests/input_pressure_test.py`. `ValueError: substring not found`
- `python-tests:tests/rustiness_regressions_test.py`. `error[E0433]: failed to resolve: could not find handlers in the crate root`
- `python-tests:tests/xhci_procfs_x86_test.py`. `error[E0432]: unresolved import super::text`

### ST-ROOT-KERNEL-CENSUS

- `rust-root-tests:tty_irq_pm_structure`. `panicked at tests/tty_irq_pm_structure.rs:777:5: the mutation's anchor is absent from the source it mutates:             drop(manager_guard);`

### ST-ARM64-LINK-FIXTURE

- `rust-root-tests:kernel_build_test`. `error: linking with scripts/kernel-link.sh failed: exit status: 1`

### IN-ARTIFACTS

- `python-tests:tests/busybox_diff_oracle_test.py`. `Missing userspace/programs/aarch64/libc-busybox.elf. Stage the ARM64 libc BusyBox or set BREENIX_BUSYBOX_BIN.`

### ST-PY-IMPORT-PATH

- `rust-root-tests:sdk_isolation`. `panicked at tests/sdk_isolation.rs:120:5: files outside the SDK suite reach the SDK:`

### ST-TOOLCHAIN-HARNESS

- `python-tests:tests/rustc_image_stage_test.py`. `FileNotFoundError: [Errno 2] No such file or directory: '$TMPDIR/tmp6gkah1af/e6/x86_64.json'`
- `python-tests:tests/selfhost_source_trees_test.py`. `AssertionError: 'ba791d1e47cb03060c3beae84cb8267be7105ff7' != '63a2e4f861e9dfead6b4cc3ddc7de8265f9942a2'`
- `python-tests:tests/toolchain_image_prefix_test.py`. `AssertionError: 1 != 0 : toolchain image: $TMPDIR/toolchain-image-w9afn7yy/ext2.img is not an E6 seed for x86_64 (/usr/lib/breenix/userspace-generation.json); rebuild it with scripts/create_ext2_disk.sh`

### ST-RESTARTABLE-FAULT-ORACLE

- `rust-root-tests:restartable_fault_structure`. `panicked at tests/restartable_fault_structure.rs:293:5: the xstate image is written to the user stack inside export_signal`

### ST-SUITE-RESULTS

- `python-tests:tests/prelatch_observations_test.py`. `AssertionError: 'controls.failure_records(suite, name, matches!(outcome, Outcome::Fail { .. }))' not found in '//! Effort-suite runner.\n//!\n//! A suite binary (/sbin/suite-<id>) declares its categories and cases as …`
- `python-tests:tests/suite_panel_storage_test.py`. `ValueError: substring not found`
- `rust-root-tests:suite_result_records`. `panicked at tests/suite_result_records.rs:134:40: called Option::unwrap() on a None value`

### ST-TOOLCHAIN-SIGNATURE

- `python-tests:tests/rust_host_elf_parity_test.py`. `TypeError: '<' not supported between instances of 'str' and 'int'`

### ST-MODULE-PATH-PARSER

- `rust-root-tests:repo_symlink_hygiene`. `panicked at tests/repo_symlink_hygiene.rs:83:13: expected a literal module path`

### CD-RUSTFMT-DRIFT

- `rust-root-tests:teardown_rustfmt_structure`. `panicked at tests/teardown_rustfmt_structure.rs:12:5: full-provider rustfmt failed: Diff in kernel/src/tracing/providers/teardown.rs:3581:`

### ST-A-PROCFS-LOOKUP

- `python-tests:tests/procfs_receive_lookup_host.py`. `error[E0425]: cannot find function lookup_pid_relative in this scope`

### CD-X86-FAULT-PROFILES

- `kernel-x86:test_divide_by_zero`. `error[E0425]: cannot find function test_exit_qemu in the crate root`
- `kernel-x86:test_invalid_opcode`. `error[E0425]: cannot find function test_exit_qemu in the crate root`
- `kernel-x86:test_page_fault`. `error[E0425]: cannot find function test_exit_qemu in the crate root`

### CD-ARM64-LR-MUTATION

- `kernel-arm64:lr_poison_oracle`. `error[E0308]: mismatched types`

## Commands with more than one cause

- `teardown_structure` has two failed cases. Lane B's futex census still expects the prior
  index layout. Lane A's leak census finds `Box::leak` in the BreenFS host dirty-pool and node
  cache helpers. The command appears once in the counts.
- `pipe_fifo_blocking_structure` inherits the console scratch-allocation failure and has five
  separate red cases covering witness identity, exec and row-drop release, writer close
  notification, close call coverage, and retention past the process-manager guard.
- `console_read_structure` inherits the scratch-allocation failure and also expects the
  previous terminal descriptor-slot reservation API.
- `boot_progress_test.py` reports a blanket network-share case limit and a stale allowance key.
  The check exercises runner policy through fixtures.
