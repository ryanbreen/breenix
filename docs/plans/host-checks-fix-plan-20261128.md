# Host-check fix plan, 2026-11-28

Ruling DEV-56(2a) asks for the failures in
[host-checks-inventory-20261128.md](host-checks-inventory-20261128.md) to be triaged into
root-cause clusters, with a fix plan sized for up to four parallel fix lanes. This is that plan.
It covers the 339 failing checks of the run at `7f9baa86` (main `3a4e00cb`). That run counted 340:
the runner then ran `libs/libgfx-ref`'s tests on parallel threads, which `scripts/host-test-graphics.sh`
does not do (it passes `--test-threads=1`) because the graphics crates' work counters are process-wide. The runner now passes the
same flag to that driver's crates, and the inventory's last rerun line records 8 of the 8 driver crates passing. It changes no code a check tests:
the code this PR adds is the runner and its test. DEV-56(2b) governs the fixes.

## How the failures were clustered

Each failure was assigned by its mechanism, read from three things:

- the first diagnostic and failed cases the runner extracts from its log;
- the source files the check reads (its own text names them);
- the innermost repository frame of a Python traceback, which names the shared helper or
  production script that raised.

The names a compiler error cites were traced to the commit that introduced them
(`git log -S --reverse` over `kernel/src`, `userspace` and `libs`). For a check that compiles a
copy of production code, that commit is the moved code. The first diagnostic and traceback
origin of 339 of the 339 failures were read. The 8 behavior-decision and 7 code-defect clusters were read
in their code, and sample members of the large stale-harness clusters were traced to their source.
Some smaller clusters (missing artifacts, host site files, the toolchain and launcher fixtures)
were assigned from the diagnostics and origins alone. A fix lane confirms each member's cause
before it changes that member: membership is the starting assignment, not a verdict.

**The dominant cause is one harness style.** 280 of the 339 failures (26 clusters) are stale
harnesses. Most of them copy production source into a temporary crate, by string index or
`#[path]`, beside private stubs, or pin exact source text. Any refactor of the copied code breaks
them one at a time. The E2 sleepable-context work broke a run of them in the last two days: park
(70c0c43a), the block I/O caller rule (547f6c9d), the lock types (da23e79d) and E2.5's
`GenerationPin` (72a7bd28). DEV-56(2b) already names the remedy: replace a copied-source harness
with a check that drives the production code through a seam. Host-test crates exist for most
areas: `tools/gpu-host-tests`, `tools/ui-host-tests`, `tools/breenfs-host-tests`, `tools/vfs-host-tests`
and `tools/block-host-tests`. The `#[path]` seam tests in the root package are the other style
DEV-56(2b) keeps; they break when a production file gains a module the stubs lack, which is cheap to repair.

## Summary

| Cluster | Kind | Lane | Size | Checks |
| --- | --- | ---: | --- | ---: |
| `ST-ROOT-AUTODISCOVERY` Root package compiles test files that another crate or harness owns | stale harness | 1 | M | 22 |
| `ST-METAL-SCORE-IMPORT` `scripts/metal/metal_score.py` imports a sibling that run_path cannot find | stale harness | 1 | S | 10 |
| `ST-PY-IMPORT-PATH` Python checks import in-tree modules without putting their directory on the path | stale harness | 1 | S | 6 |
| `CD-SDK-VENDOR-TEST-PATHS` The SDK vendors libbreenix with its `[[test]]` paths into the repository | code defect | 1 | S | 1 |
| `CD-CLAIM-LINT-DOC` `docs/gui/screen-proof.md` fails claim-lint | code defect | 1 | S | 1 |
| `CD-GENERATED-STALE` A committed generated file is stale | code defect | 1 | S | 1 |
| `ST-TREE-WALK-BINARY` A source scan reads binary fixtures as UTF-8 | stale harness | 1 | S | 1 |
| `ST-SUITE-MANIFEST-COUNTS` Suite verdict fixtures disagree with the manifests' case counts | stale harness | 1 | S | 2 |
| `ST-TIMESTAMP-RACE` An incremental-build check compares nanosecond timestamps | stale harness | 1 | S | 1 |
| `IN-TOOL-ARGS` Runners that need tool paths have no zero-argument entry point | missing input | 1 | M | 18 |
| `IN-TOOLCHAIN-PINS` Toolchain Cargo tests read unset pins and unbuilt sibling binaries | missing input | 1 | M | 7 |
| `IN-ARTIFACTS` Checks read build outputs that no step of theirs produces | missing input | 1 | M | 10 |
| `IN-RUST-FORK-LLVM` LLVM and C++ runtime checks read the Rust fork's llvm-project submodule | missing input | 1 | S | 2 |
| `IN-HOST-SITE` Metal checks read the operator's private site files | missing input | 1 | S | 3 |
| `IN-HOST-PRIVILEGE` A check needs an operation macOS refuses an unprivileged user | missing input | 1 | S | 1 |
| `EP-NOSTD-CRATES` `libs/libbreenix-libc` has no host `cargo test` entry point | missing input | 1 | S | 1 |
| `ST-LAUNCHER-FIXTURES` Launcher and image-script fixtures no longer match their scripts | stale harness | 1 | M | 7 |
| `ST-METAL-TOOL-FIXTURES` Metal tool fixtures lag the paired-generation and console changes | stale harness | 1 | M | 8 |
| `ST-TOOLCHAIN-HARNESS` Toolchain port checks assume staged K-series outputs or changed records | stale harness | 1 | M | 4 |
| `DEC-PERSISTENT-SIZE` A copy check assumes the host filesystem stores holes sparsely | behavior decision | 1 | S | 1 |
| `CD-OOM-INVENTORY-ROW` #3318 added an allocation site with no OOM inventory row | code defect | 4 | S | 1 |
| `CD-RUSTFMT-DRIFT` Kernel files fail the rustfmt checks that guard them | code defect | 4 | S | 2 |
| `CD-LOG-FORMAT` A kernel log prints a path as a byte array | code defect | 4 | S | 1 |
| `ST-HOST-CRATE-MODULES` `tools/console-host-tests` lacks the `input` module `vt.rs` uses | stale harness | 4 | S | 1 |
| `ST-ROOT-KERNEL-CENSUS` Kernel structure censuses no longer match the code they guard | stale harness | 4 | M | 9 |
| `ST-ROOT-SEAM-STUBS` Kernel, libc and metal seam tests lack modules their production files now use | stale harness | 4 | M | 14 |
| `ST-FS-SOURCE-COPIES` Filesystem harnesses compile copied BreenFS, ext2 and UFS slices | stale harness | 4 | M | 9 |
| `ST-FS-TEXT-PINS` Filesystem checks pin moved text | stale harness | 4 | S | 6 |
| `ST-FS-BEHAVIOR` Filesystem fixture checks fail | stale harness | 4 | S | 2 |
| `ST-CORE-SOURCE-COPIES` Kernel-core Python harnesses compile copied slices | stale harness | 4 | M | 9 |
| `DEC-TEARDOWN-CENSUS` Four teardown census cases wait on decisions 1-4 | behavior decision | 4 | S | 1 |
| `DEC-BLOCK-CACHE-OOM` The block cache aborts under the ext2 FIFO OOM check | behavior decision | 4 | M | 1 |
| `DEC-BARE-COREPROOF` `boot_tests,coreproof` with no component does not compile | behavior decision | 4 | S | 1 |
| `DEC-X86-ENOSYS-FB` x86's ENOSYS stub set now includes the framebuffer calls | behavior decision | 4 | S | 1 |
| `ST-INCRATE-TESTS` In-crate tests lag their own crate | stale harness | 3 | S | 2 |
| `ST-ROOT-UI-CENSUS` Root-package UI censuses and seams drifted | stale harness | 3 | M | 15 |
| `CD-GUSKIT-SIGSYS` Guskit's native dispatch test dies on SIGSYS | code defect | 3 | M | 1 |
| `ST-UI-SOURCE-COPIES` UI, bwm, Breengel and suite harnesses compile copied slices | stale harness | 3 | L | 36 |
| `ST-UI-TEXT-PINS` UI checks pin source text that moved | stale harness | 3 | M | 10 |
| `ST-UI-BEHAVIOR` UI behaviour checks whose expectation changed | stale harness | 3 | S | 2 |
| `DEC-INPUT-COVERAGE-Q1` Input coverage still requires the absolute-device row W27 removed | obsolete test | 3 | S | 1 |
| `DEC-ENCODER-REACH` The PNG encoder is reachable from userspace programs | behavior decision | 3 | S | 1 |
| `DEC-HOST-PTY-SIGHUP` bterm's hang-up check on a macOS host | behavior decision | 3 | S | 1 |
| `DEC-SUITE-SETUP` Suite setup failures before the case table | behavior decision | 3 | M | 1 |
| `ST-SCREEN-CHECKPOINTS` Synthetic captures lack the approved screen checkpoints | stale harness | 2 | S | 8 |
| `ST-GT710-SUITE-FIXTURES` Fixtures for `scripts/metal/gt710-suite` lag its capture format | stale harness | 2 | M | 8 |
| `ST-GPU-SOURCE-COPIES` GT 710 and GPU harnesses compile slices of kernel source beside private stubs | stale harness | 2 | L | 56 |
| `ST-GPU-TEXT-PINS` GPU checks pin source text that moved | stale harness | 2 | M | 19 |
| `ST-GPU-BEHAVIOR` GPU behaviour checks whose fixtures or expectations drifted | stale harness | 2 | M | 13 |

| Kind | Clusters | Checks |
| --- | ---: | ---: |
| stale harness | 26 | 280 |
| missing input | 7 | 42 |
| code defect | 7 | 8 |
| behavior decision | 8 | 8 |
| obsolete test | 1 | 1 |
| **Total** | **49** | **339** |

## Lanes and their order

The four lanes can start together. Each owns the test files of its clusters' members (the member
lists below) and the other files the table names, and these sets are disjoint. The name patterns
in the table are the usual owner of a file; 8 members are exceptions and stay with the cluster
that owns their cause:

- lane 1 owns `tests/gt710_probe_routes_test.py`, `tests/libc_host_test.py`,
  `tests/suite_resume_test.py`, `tests/suite_verdict_test.py` and `tests/ui_bundle_disk_test.py`;
- lane 2 owns `tests/breengel_runtime_display_test.py`, `tests/breengel_x86_image_test.py` and
  `tests/wm_pointer_removal_test.py`.

Of the other 30 members whose names match another lane's pattern, 6 are the UI `*_structure.rs`
files the table gives lane 3. The remaining 24 need no edit to the test file:
`ST-METAL-SCORE-IMPORT` (10) is fixed in `scripts/metal/metal_score.py`, `ST-ROOT-AUTODISCOVERY`
(13) in the root `Cargo.toml` alone, and `CD-CLAIM-LINT-DOC` (1) in `docs/gui/screen-proof.md`.

| Lane | Owns | Starts with |
| --- | --- | --- |
| 1. Plumbing, inputs and entry points | the root `Cargo.toml`; `scripts/metal/metal_score.py`; `sdk/builder/rust-vendor.py`; `docs/gui/screen-proof.md`; `userspace/programs/src/suite_breengel/stage_boot_markers.in`; the committed and missing lockfiles under `libs/`; a toolchain host-check driver under `toolchain/tests/`; the tests in its clusters (toolchain, launcher, metal tool, SDK and suite-verdict tests) | `ST-ROOT-AUTODISCOVERY` and `ST-METAL-SCORE-IMPORT`, then `ST-PY-IMPORT-PATH`: three changes (one M, two S) that clear 38 checks |
| 2. GPU and GT 710 | `tests/gt710_*`, `tests/gpu_*`, `tests/screen_*`, `tests/display_*`, `tests/desktop_gpu_*`, `tests/console_gpu_*`, `tests/ns7_*`, `tests/gt710_synthetic.py`, `tests/a3_qemu_*`, `tools/gpu-host-tests` | `ST-SCREEN-CHECKPOINTS` and `ST-GT710-SUITE-FIXTURES` (shared fixture builders), then the seam port |
| 3. Desktop, UI and suites | `tests/bwm_*`, `ui_*`, `uitest_*`, `guskit_*`, `wm_*`, `window_*`, `breengel_*` (not `gt710_breengel_*`), `demo*`, `suite_*`, `smbfsd_*`; the root UI structure tests; `tools/ui-host-tests`; `libs/bgl`, `libs/libuitest`, `docs/gui/input.md` | `ST-INCRATE-TESTS`, then `ST-ROOT-UI-CENSUS` |
| 4. Kernel core, filesystems and libc | `tests/*_structure.rs` other than UI ones; the root seam tests; `tests/breenfs_*`, `ext2_*`, `ufs_*`, `vfs_*`, `namei_*`, `watchdog_*`, `ahci_*`, `virtio_*`, `serial_*`, `libc_*`; `tools/console-host-tests`, `ipc-host-tests`, `kmem-host-tests`, `breenfs-host-tests`, `vfs-host-tests`, `tools/breenfs`; `docs/plans/e1-oom-inventory.json`; the kernel files its code defects name | `CD-OOM-INVENTORY-ROW`, `CD-RUSTFMT-DRIFT`, `CD-LOG-FORMAT`, `ST-HOST-CRATE-MODULES`: four small real defects |

Two cross-lane edges, each settled by order:

- **The root manifest.** Lane 1's `ST-ROOT-AUTODISCOVERY` edits only the root `Cargo.toml`
  (`autotests = false` and an explicit `[[test]]` list of the root's own targets). It moves no
  file, so the owning crates' manifests, which lanes 2 and 3 own, are untouched. Lanes 3 and 4 add
  no root targets until it lands. It is the first item of lane 1.
- **Kernel source.** Only lane 4 edits `kernel/src`. A lane 2 or lane 3 fix that finds a real kernel
  defect files it for lane 4 with its deterministic check, or waits for lane 4 to finish its
  current item.

Order of value across the lanes:

1. Lane 1's first three clusters (38 checks for one M and two S changes).
2. Lane 4's real defects. `CD-OOM-INVENTORY-ROW` is a red that #3318 introduced, which DEV-56(2e)
   says the introducing PR fixes. The rest are formatting, a byte-array log and a host-crate module.
3. Lane 4's kernel censuses (`ST-ROOT-KERNEL-CENSUS`). They guard scheduler, AHCI, TTY IRQ and ASID
   invariants, and some may be real regressions from the E1 and E2 work. They come before any
   seam port.
4. The seam ports in lanes 2, 3 and 4. They are mechanical and the largest by count.

Each lane checks its work with `scripts/host-checks.py run --check ID` per member, then
`run --group <its groups>` once at its final head. The lane is done when its clusters' members
pass or are deleted or skipped under DEV-56(2b) with the reason in the commit.

## Findings with no failing check

- **`HY-LOCKFILES` (lane 1, S).** `libs/libicon/Cargo.lock` is stale. `libbreenix` gained
  `input-abi` in c12c8e27 (2026-11-04), and any `cargo test` of libicon rewrites the lockfile. `libs/bgl`,
  `libs/breengel`, `libs/libimg-encode` and `libs/libuitest` have no committed `Cargo.lock`, so each
  run writes one. They are the 5 worktree changes the run left. Commit the 5 lockfiles. A
  `--locked` host run would then catch the next drift.
- **`CD-ARM64-STRESS-WARNINGS` (lane 4, S).** The ARM64 `kthread_stress_test` profile builds with 3
  warnings in `kernel/src/main_aarch64.rs`: an unreachable statement, an assignment to `init_launch`
  that is not read, and an unused `init_elf`. The zero-warning rule makes this a defect.
- **`ST-OOM-ROWS-FOR-DELETED-FUNCTIONS` (lane 4, S).** `docs/plans/e1-oom-inventory.json` still names
  `ProcessPageTable::custody_frames_for_gate` (line 2902), `launch_init_from_elf` (line 2714) and
  `start_completion_pollers` (line 365). `git grep` finds 0 definitions of the three functions in
  `kernel/src`. The `kmem-host-tests` checker accepts a row for a missing function; make it refuse
  one (check-first), then delete the 3 rows (#3315 review, finding 5).
- **`CD-TEARDOWN-FIXTURE-EXPECT` (lane 4, S).** The x86 boot-test fixtures in
  `kernel/src/tracing/providers/teardown.rs` `.expect()` the fallible `Thread::new`, so an allocation
  failure panics the boot instead of failing one test. `reclaim_busy_oracle.rs` turns the same case
  into a `member_create_failed` verdict (#3315 review).
- **`ST-ARM64-LAYOUT-DMA-SIZE` (lane 1, S).** `scripts/check-arm64-image-layout.py:55` reads the
  generic `L2_BLOCK_SIZE` as the DMA size, which leaves the identifier branch on the next line dead.
  It gives the same answer today but no longer derives the size from the DMA mapping (#3315 review).
- **Unbuilt kernel features.** 32 of the 73 kernel features are named by 0 build scripts, so no
  profile builds them (the inventory lists them). Decision 16.

## Clean-room items (DEV-56(2c))

- **`CR-QEMU-SOURCE` (lane 2, S): remove.** `tests/a3_qemu_blob_cache_test.py`,
  `tests/a3_qemu_egl_init_test.py` (both f8b48d94) and `tests/a3_qemu_renderer_test.py` (fb129327)
  read QEMU implementation source and headers from a patched build tree. DEV-56(2c) rules them
  removed. Their behaviour (the GL blob cache, EGL initialisation and the renderer path the QEMU-GL
  build carries) is rewritten from the virtio-gpu specification and our own observable outputs if
  it matters; otherwise the removal commit says so. The runner already does not run them.
- **`tests/busybox_diff_test.py`: decision 15.**
- **The other BusyBox harnesses stay.** `libc_busybox_build_test.py` and
  `libc_busybox_install_test.py` drive our build and install scripts with fake tools and read our
  own scripts and their fixture files. `toolchain/tests/busybox_sh/*` builds BusyBox with our toolchain and runs the
  binaries, which is the libc effort's acceptance. Of these 3, 0 read BusyBox source text.
- **The repository-wide citation scan of DEV-29 Q1** is outside this plan.

## Clusters by lane

Each cluster gives its kind, its size (S is one small PR, M several or one large, L an effort), the checks it fails, the cause with the moved code where there is one, the fix, and its members as runner check ids. Clusters are in each lane's order of value.

### Lane 1: plumbing, inputs and entry points (20 clusters, 107 checks)

#### ST-ROOT-AUTODISCOVERY: Root package compiles test files that another crate or harness owns

- **Kind:** stale harness. **Size:** M. **Checks:** 22.
- **Cause:** Cargo auto-discovers each top-level `tests/*.rs` as a root-package target. These files are `[[test]]` targets of `tools/ui-host-tests`, `tools/gpu-host-tests`, `libs/libbreenix` or `libs/screen-capture`, modules that `libs/libbreenix/src/suite.rs` includes, or fragments a Python harness compiles with its own `--extern` list. In the root package they lack their crates, cfg and generated inputs.
- **Fix:** Set `autotests = false` in the root `Cargo.toml` with an explicit `[[test]]` list of the root's own targets, which excludes this cluster's members and any other file an owner names. Their owners keep running them. Moving the owned files under per-owner subdirectories is the cleaner end state, but it edits manifests lanes 2 and 3 own, so it waits until those lanes finish. In the same PR the runner takes the root targets from that `[[test]]` list instead of `tests/*.rs`.
- **Members:** `rust-root-tests:atomic_fixed_picture_test`, `rust-root-tests:boot_ribbon_capture_test`, `rust-root-tests:bwm_core_input`, `rust-root-tests:console_fixed_picture_test`, `rust-root-tests:console_panel_vt_test`, `rust-root-tests:console_restore_test`, `rust-root-tests:gt710_bench_test`, `rust-root-tests:gt710_c2_test`, `rust-root-tests:gt710_coverage_cost_test`, `rust-root-tests:gt710_probe_encode_test`, `rust-root-tests:gt710_sampled_encode_test`, `rust-root-tests:gui_apps_shell_output`, `rust-root-tests:guskit_argv`, `rust-root-tests:guskit_collab`, `rust-root-tests:guskit_session_dialog`, `rust-root-tests:image_panel_test`, `rust-root-tests:libc-malloc-interim-cases`, `rust-root-tests:libc-string-words-cases`, `rust-root-tests:screen_capture_test`, `rust-root-tests:suite_intent_test`, `rust-root-tests:suite_screen_test`, `rust-root-tests:ui_canonical`

#### ST-METAL-SCORE-IMPORT: `scripts/metal/metal_score.py` imports a sibling that run_path cannot find

- **Kind:** stale harness. **Size:** S. **Checks:** 10.
- **Cause:** 92a0f1c5 (2026-11-21) added `from metal_persist import ...` to `metal_score.py`. Run as a script its directory is on `sys.path`; the GT 710 report tests load it with `runpy.run_path`, where it is not.
- **Fix:** Have `metal_score.py` put its own directory on `sys.path` the way `metal-build` does (`TOOLS`), in one commit. 1 member, `gt710_alpha_report_test.py`, also fails 2 cases on missing screen checkpoints and clears only when `ST-SCREEN-CHECKPOINTS` lands too.
- **Members:** `python-tests:tests/gt710_alpha_report_test.py`, `python-tests:tests/gt710_aperture_report_test.py`, `python-tests:tests/gt710_channel_report_test.py`, `python-tests:tests/gt710_context_milestone_test.py`, `python-tests:tests/gt710_contexts_report_test.py`, `python-tests:tests/gt710_inventory_report_test.py`, `python-tests:tests/gt710_isolation_report_test.py`, `python-tests:tests/gt710_lifetime_report_test.py`, `python-tests:tests/gt710_shapes_report_test.py`, `python-tests:tests/gt710_vm_report_test.py`

#### ST-PY-IMPORT-PATH: Python checks import in-tree modules without putting their directory on the path

- **Kind:** stale harness. **Size:** S. **Checks:** 6.
- **Cause:** The checks import `tests.<module>`, `userspace_generation`, `transfer_fixture`, `vm_site` or `metal_persist` from `scripts/`, `scripts/metal/` or the repository root. They pass only with a hand-set PYTHONPATH, which the #3315 inventory supplied and this runner does not.
- **Fix:** Each check adds the directory it imports from, as the passing checks already do. `rust-root-tests:sdk_isolation` runs `sdk/tests/build_root_test.py` and clears with it.
- **Members:** `python-sdk:sdk/tests/build_root_test.py`, `python-tests:tests/cargo_image_stage_test.py`, `python-tests:tests/qemu_desktop_stage_test.py`, `python-tests:tests/vm_candidate_test.py`, `rust-root-tests:sdk_isolation`, `shell-tests:tests/vm-persistent-test.sh`

#### CD-SDK-VENDOR-TEST-PATHS: The SDK vendors libbreenix with its `[[test]]` paths into the repository

- **Kind:** code defect. **Size:** S. **Checks:** 1.
- **Cause:** `sdk/builder/rust-vendor.py` keeps the `[[test]]` tables whose `path = "../../tests/..."` point outside the vendored crate.
- **Fix:** Drop `[[test]]` tables in the normalized manifest, as it already drops the suite harness sources.
- **Members:** `python-sdk:sdk/tests/rust_vendor_test.py`

#### CD-CLAIM-LINT-DOC: `docs/gui/screen-proof.md` fails claim-lint

- **Kind:** code defect. **Size:** S. **Checks:** 1.
- **Cause:** `tests/screen_proof_contract_check.sh` runs `scripts/claim-lint.py` on it; it reports 3 findings.
- **Fix:** Reword or cite the 3 claims.
- **Members:** `shell-tests:tests/screen_proof_contract_check.sh`

#### CD-GENERATED-STALE: A committed generated file is stale

- **Kind:** code defect. **Size:** S. **Checks:** 1.
- **Cause:** `userspace/programs/src/suite_breengel/stage_boot_markers.in` no longer matches its generator.
- **Fix:** Regenerate it with the command the check names and commit it.
- **Members:** `python-tests:tests/gen_stage_boot_markers_test.py`

#### ST-TREE-WALK-BINARY: A source scan reads binary fixtures as UTF-8

- **Kind:** stale harness. **Size:** S. **Checks:** 1.
- **Cause:** `userspace_markers` reads each file under `kernel/src`; f3ceabdf (2026-10-28) added binary GK208 capability fixtures (`kernel/src/gpu/gk208/caps/*.bgra`, `*.inputs`).
- **Fix:** Scan `*.rs` only.
- **Members:** `rust-root-tests:userspace_markers`

#### ST-SUITE-MANIFEST-COUNTS: Suite verdict fixtures disagree with the manifests' case counts

- **Kind:** stale harness. **Size:** S. **Checks:** 2.
- **Cause:** The toolchain suite now lists 73 cases where the fixture serial starts 70; the disk suite's memory allowance changed.
- **Fix:** Regenerate the fixture serials from the manifests.
- **Members:** `python-tests:tests/suite_verdict_test.py`, `python-tests:tests/vm_suite_disk_test.py`

#### ST-TIMESTAMP-RACE: An incremental-build check compares nanosecond timestamps

- **Kind:** stale harness. **Size:** S. **Checks:** 1.
- **Cause:** `userspace_incremental_test.py` asserts an unchanged mtime that a rebuild in the same run rewrote.
- **Fix:** Compare content digests, or isolate the build tree.
- **Members:** `python-tests:tests/userspace_incremental_test.py`

#### IN-TOOL-ARGS: Runners that need tool paths have no zero-argument entry point

- **Kind:** missing input. **Size:** M. **Checks:** 18.
- **Cause:** The toolchain runners and four tests/ scripts require `--bas`, `--bcc`, `--clang`, `--elfcheck`, a staged sysroot or similar, which only a driver supplies. Run alone they stop with a usage error, so no host run reaches them.
- **Fix:** One toolchain host-check driver (`toolchain/tests/host-checks.sh` or a runner group) that builds the workspace binaries once and passes their paths, and for the pinned-clang and staged-sysroot inputs, skips loudly naming the missing input (DEV-56(2b)).
- **Members:** `python-tests:tests/bld_allocation_budget.py`, `python-tests:tests/e6_abi_test.py`, `python-tests:tests/e6_runtime_test.py`, `python-tests:tests/libc_host_test.py`, `python-tests:tests/rust_host_libc_abi_test.py`, `python-tests:tests/rust_host_link_test.py`, `python-tests:tests/toolchain_bundle_test.py`, `python-tests:tests/toolchain_sysroot_test.py`, `python-toolchain:toolchain/tests/bar/run.py`, `python-toolchain:toolchain/tests/bas/run.py`, `python-toolchain:toolchain/tests/bcc/interop.py`, `python-toolchain:toolchain/tests/bcc/linux_dev.py`, `python-toolchain:toolchain/tests/bcc/records.py`, `python-toolchain:toolchain/tests/bcc/varargs.py`, `python-toolchain:toolchain/tests/bcc/x87.py`, `python-toolchain:toolchain/tests/bmake/project_host.py`, `python-toolchain:toolchain/tests/elfcheck/run.py`, `python-toolchain:toolchain/tests/libc-suite/run.py`

#### IN-TOOLCHAIN-PINS: Toolchain Cargo tests read unset pins and unbuilt sibling binaries

- **Kind:** missing input. **Size:** M. **Checks:** 7.
- **Cause:** `bas`, `bmake` and the toolchain suite tests read `BREENIX_TOOLCHAIN_CLANG`, `_SHA256` or `TOOLCHAIN_ARM_BUNDLE` with `os.environ[...]`; `bcc` and `bld` tests run `toolchain/target/debug/bld` and `elfcheck`, which `cargo test -p <one package>` does not build; one `bld` case reads a host-`ar` archive as ELF members.
- **Fix:** Build the sibling binaries from the test (Cargo's `CARGO_BIN_EXE_*` only covers its own package) or run the workspace as one `cargo test --workspace`; read the pins with a loud skip naming them.
- **Members:** `python-tests:tests/toolchain_cc_corpus_test.py`, `python-tests:tests/toolchain_suite_linker_test.py`, `python-toolchain:toolchain/tests/bcc/c17_corpus.py`, `rust-toolchain:bas`, `rust-toolchain:bcc`, `rust-toolchain:bld`, `rust-toolchain:bmake`

#### IN-ARTIFACTS: Checks read build outputs that no step of theirs produces

- **Kind:** missing input. **Size:** M. **Checks:** 10.
- **Cause:** Inputs such as `userspace/programs/target/kd/*.so`, an x86-64 userspace build, an ext2 session disk, `qemu-uefi`, LLVM readers on an ARM64 build, and the rust-host libc staging are read from the tree, not built.
- **Fix:** Per DEV-56(2b): each check builds what it reads, or skips loudly naming the input; the runner can add an `inputs` step where a build is shared, as it does for the ARM64 test programs.
- **Members:** `python-tests:tests/cargo_port_test.py`, `python-tests:tests/cxx_runtime_probe_test.py`, `python-tests:tests/gt710_probe_routes_test.py`, `python-tests:tests/i6300esb_mmio_test.py`, `python-tests:tests/k6_link_record_test.py`, `python-tests:tests/rust_host_probe_test.py`, `python-tests:tests/rust_link_image_stage_test.py`, `python-tests:tests/x86_qemu_policy_test.py`, `rust-crates:libs/ld-breenix`, `rust-root-tests:exec_segments`

#### IN-RUST-FORK-LLVM: LLVM and C++ runtime checks read the Rust fork's llvm-project submodule

- **Kind:** missing input. **Size:** S. **Checks:** 2.
- **Cause:** `rust-fork.sh sync` checks out `library/` sparsely; `rust-fork/src/llvm-project` is absent from a synced worktree.
- **Fix:** Read the pinned llvm-project commit from `rust-fork.toml` or the fork's tree object, or skip loudly.
- **Members:** `python-tests:tests/cxx_runtime_test.py`, `python-tests:tests/llvm_port_test.py`

#### IN-HOST-SITE: Metal checks read the operator's private site files

- **Kind:** missing input. **Size:** S. **Checks:** 3.
- **Cause:** They open `~/.config/breenix-metal/host.env` or `/var/lib/breenix-metal`, which a host-check machine need not have.
- **Fix:** Inject the site through a fixture directory, as the passing metal checks do.
- **Members:** `python-tests:tests/metal_persistent_test.py`, `python-tests:tests/metal_smb_test.py`, `python-tests:tests/suite_resume_test.py`

#### IN-HOST-PRIVILEGE: A check needs an operation macOS refuses an unprivileged user

- **Kind:** missing input. **Size:** S. **Checks:** 1.
- **Cause:** `service_logs_recovery` gets EPERM (`Operation not permitted`) on this host.
- **Fix:** Use a fixture that needs no privilege, or skip loudly on hosts that refuse it.
- **Members:** `rust-root-tests:service_logs_recovery`

#### EP-NOSTD-CRATES: `libs/libbreenix-libc` has no host `cargo test` entry point

- **Kind:** missing input. **Size:** S. **Checks:** 1.
- **Cause:** Its `.cargo/config.toml` targets Breenix and is not read through `--manifest-path`; on the host its `#[cfg(test)]` modules use `std` without `extern crate std`. Its behaviour is run by the `tests/libc_*` harnesses.
- **Fix:** Either list it as not host-testable in the runner, with the harnesses that cover it, or give its test modules `extern crate std`. See decision 11.
- **Members:** `rust-crates:libs/libbreenix-libc`

#### ST-LAUNCHER-FIXTURES: Launcher and image-script fixtures no longer match their scripts

- **Kind:** stale harness. **Size:** M. **Checks:** 7.
- **Cause:** These tests copy `run.sh`, `boot-interactive.sh`, `create_ext2_disk.sh` or the QEMU launch helpers into a temporary tree with fakes. The scripts gained inputs and steps (Vigil registration, UTC clock lines, the QoS launcher, a payload size variable) that the fixtures do not supply or expect.
- **Fix:** Give each fixture the new inputs, or drive the script's own functions through a seam instead of copying it.
- **Members:** `python-tests:tests/boot_interactive_qmp_test.py`, `python-tests:tests/boot_progress_test.py`, `python-tests:tests/networking_resolve_image_test.py`, `python-tests:tests/qemu_gl_test.py`, `python-tests:tests/qemu_ui_launch_test.py`, `python-tests:tests/stall_launchers_test.py`, `python-tests:tests/ui_bundle_disk_test.py`

#### ST-METAL-TOOL-FIXTURES: Metal tool fixtures lag the paired-generation and console changes

- **Kind:** stale harness. **Size:** M. **Checks:** 8.
- **Cause:** The metal_tools, console, persistent, remote-upgrade, server-target and SMB checks assert flows that 8984c68f and the paired-generation work changed. `test_tools_carry_no_site_values` flags QEMU's user-network gateway `10.0.2.2` in `transfer-hostssh` (decision 10).
- **Fix:** Update each fixture to the current flow; settle decision 10 for the gateway constant.
- **Members:** `python-tests:tests/init_bsshd_receipt_test.py`, `python-tests:tests/metal_breenfs_install_recovery_test.py`, `python-tests:tests/metal_console_test.py`, `python-tests:tests/metal_prebuilt_test.py`, `python-tests:tests/metal_tools_test.py`, `python-tests:tests/remote_upgrade_test.py`, `python-tests:tests/selfhost_mac_receipt.py`, `python-tests:tests/server_target_test.py`

#### ST-TOOLCHAIN-HARNESS: Toolchain port checks assume staged K-series outputs or changed records

- **Kind:** stale harness. **Size:** M. **Checks:** 4.
- **Cause:** The cargo, rustc, rust-link and K6 checks read pinned outputs and link records from earlier staging.
- **Fix:** Re-derive each expectation from the producer, or move the check behind the staged input with a loud skip.
- **Members:** `python-tests:tests/cargo_suite_test.py`, `python-tests:tests/rust_link_suite_test.py`, `python-tests:tests/rustc_port_test.py`, `python-tests:tests/toolchain_inventory_test.py`

#### DEC-PERSISTENT-SIZE: A copy check assumes the host filesystem stores holes sparsely

- **Kind:** behavior decision. **Size:** S. **Checks:** 1.
- **Cause:** `persistent_migrate_test.py:91` asserts `st_blocks * 512 < st_size` for a sparse copy; on this host's APFS the copy reports 1052672 allocated bytes for 1048578.
- **Fix:** See decision 14.
- **Members:** `python-tests:tests/persistent_migrate_test.py`

### Lane 2: GPU and GT 710 checks (5 clusters, 104 checks)

#### ST-SCREEN-CHECKPOINTS: Synthetic captures lack the approved screen checkpoints

- **Kind:** stale harness. **Size:** S. **Checks:** 8.
- **Cause:** `scripts/screen-verdict.py` raises `missing checkpoint` when a capture omits a checkpoint from `docs/suites/frames/checkpoints.json` (since 34654915 and 9b91ffd7). The GPU report fixtures omit them.
- **Fix:** Have the synthetic capture builder emit each approved checkpoint, or mark the case unobservable as the format allows.
- **Members:** `python-tests:tests/gt710_breengel_full_test.py`, `python-tests:tests/gt710_breengel_selection_test.py`, `python-tests:tests/gt710_clock_report_test.py`, `python-tests:tests/gt710_performance_report_test.py`, `python-tests:tests/gt710_presentation_selection_test.py`, `python-tests:tests/gt710_resources_report_test.py`, `python-tests:tests/screen_perturb_acceptance_test.py`, `python-tests:tests/screen_sor_crc_test.py`

#### ST-GT710-SUITE-FIXTURES: Fixtures for `scripts/metal/gt710-suite` lag its capture format

- **Kind:** stale harness. **Size:** M. **Checks:** 8.
- **Cause:** The suite now checks ancestry with real `git merge-base`, a step-capture callback signature, two-boot producer identity and one PCI record; the tests' synthetic captures predate them.
- **Fix:** Update `tests/gt710_synthetic.py` and the fixtures it builds to the current format.
- **Members:** `python-tests:tests/breengel_runtime_display_test.py`, `python-tests:tests/gt710_panic_capture_identity_test.py`, `python-tests:tests/gt710_panic_route_test.py`, `python-tests:tests/gt710_retained_verdict_test.py`, `python-tests:tests/gt710_two_boot_acceptance_test.py`, `python-tests:tests/gt710_ui_step_test.py`, `python-tests:tests/screen_acceptance_test.py`, `python-tests:tests/wm_pointer_removal_test.py`

#### ST-GPU-SOURCE-COPIES: GT 710 and GPU harnesses compile slices of kernel source beside private stubs

- **Kind:** stale harness. **Size:** L. **Checks:** 56.
- **Cause:** Each test cuts a range out of `kernel/src/gpu/**` by string index and compiles it with its own inline stub modules. Production changes then break each one separately: the E2 park and block I/O rules (70c0c43a, 547f6c9d), lock types (da23e79d), `warm_required` (c48b19b9), `restore_accepted` (f595555b), `mode_phase`/`ModeAttempt` (29b86a7b, 6c84e012), `gpu_abi` (65993984), `cpu_reading` (89fe26f3), and the window interface and display-mode changes. Two slices (`gt710_bench`, `gt710_clock`) and `screen_lifecycle` now fail only `-D warnings`, keeping a helper the new body no longer calls.
- **Fix:** DEV-56(2b): replace copied-source harnesses with checks that drive production code through a seam. `tools/gpu-host-tests` already builds GK208 modules on the host and passes; port each case there with one shared stub set, deleting the Python slice. Order by the subsystem the slice covers.
- **Members:** `python-tests:tests/desktop_gpu_admission_test.py`, `python-tests:tests/display_consumer_admission_test.py`, `python-tests:tests/gpu_batch_wait_test.py`, `python-tests:tests/gpu_large_target_view_test.py`, `python-tests:tests/gpu_test_control_reset_test.py`, `python-tests:tests/gt710_artifact_memory_test.py`, `python-tests:tests/gt710_bar_flush_test.py`, `python-tests:tests/gt710_batch_progress_test.py`, `python-tests:tests/gt710_bench_test.py`, `python-tests:tests/gt710_c1_test.py`, `python-tests:tests/gt710_ce_pause_test.py`, `python-tests:tests/gt710_clock_test.py`, `python-tests:tests/gt710_console_backing_test.py`, `python-tests:tests/gt710_console_trace_lock_test.py`, `python-tests:tests/gt710_content_receipt_test.py`, `python-tests:tests/gt710_contexts_orchestration_test.py`, `python-tests:tests/gt710_core_adapter_test.py`, `python-tests:tests/gt710_core_ownership_test.py`, `python-tests:tests/gt710_crc_ordering_test.py`, `python-tests:tests/gt710_display_evidence_test.py`, `python-tests:tests/gt710_draw_submission_test.py`, `python-tests:tests/gt710_frame_retirement_test.py`, `python-tests:tests/gt710_gr_two_channel_test.py`, `python-tests:tests/gt710_icons_admission_test.py`, `python-tests:tests/gt710_logical_mode_path_test.py`, `python-tests:tests/gt710_native_install_test.py`, `python-tests:tests/gt710_native_update_test.py`, `python-tests:tests/gt710_output_perturb_test.py`, `python-tests:tests/gt710_panic_userd_test.py`, `python-tests:tests/gt710_preemption_test.py`, `python-tests:tests/gt710_present_miss_trace_test.py`, `python-tests:tests/gt710_present_retirement_test.py`, `python-tests:tests/gt710_probe_console_test.py`, `python-tests:tests/gt710_raster_phase_test.py`, `python-tests:tests/gt710_readback_fence_wait_test.py`, `python-tests:tests/gt710_reset_retirement_test.py`, `python-tests:tests/gt710_restart_state_test.py`, `python-tests:tests/gt710_retained_acceptance_test.py`, `python-tests:tests/gt710_runtime_upload_test.py`, `python-tests:tests/gt710_scanout_extent_test.py`, `python-tests:tests/gt710_session_present_failure_test.py`, `python-tests:tests/gt710_source_alias_test.py`, `python-tests:tests/gt710_stage_proc_test.py`, `python-tests:tests/gt710_stall_snapshot_test.py`, `python-tests:tests/gt710_submitted_receipt_test.py`, `python-tests:tests/gt710_trap_ack_capture_test.py`, `python-tests:tests/gt710_upload_cost_test.py`, `python-tests:tests/gt710_upload_lifetime_test.py`, `python-tests:tests/gt710_window_front_test.py`, `python-tests:tests/gt710_window_lifetime_test.py`, `python-tests:tests/gt710_worker_fence_wait_test.py`, `python-tests:tests/ns7_acceptance_test.py`, `python-tests:tests/screen_binding_test.py`, `python-tests:tests/screen_evidence_test.py`, `python-tests:tests/screen_lifecycle_test.py`, `python-tests:tests/screen_supervision_test.py`

#### ST-GPU-TEXT-PINS: GPU checks pin source text that moved

- **Kind:** stale harness. **Size:** M. **Checks:** 19.
- **Cause:** The checks assert exact source strings or slice between two markers (`substring not found`, `not found in`, an empty `max()`); the code was renamed or moved.
- **Fix:** Fold each into the seam port above, or replace the pin with a behavioural assertion. Updating only the needle is not enough when the code's behaviour is what the check is for.
- **Members:** `python-tests:tests/console_gpu_admission_test.py`, `python-tests:tests/console_gpu_owner_path_test.py`, `python-tests:tests/gpu_expect_test.py`, `python-tests:tests/gt710_ce_transfers_test.py`, `python-tests:tests/gt710_display_restore_test.py`, `python-tests:tests/gt710_fifo_present_test.py`, `python-tests:tests/gt710_latched_observation_test.py`, `python-tests:tests/gt710_observation_path_test.py`, `python-tests:tests/gt710_owner_mode_restore_test.py`, `python-tests:tests/gt710_present_acceptance_test.py`, `python-tests:tests/gt710_present_test.py`, `python-tests:tests/gt710_probe_startup_test.py`, `python-tests:tests/gt710_probe_window_test.py`, `python-tests:tests/gt710_readback_aperture_test.py`, `python-tests:tests/gt710_request_batch_test.py`, `python-tests:tests/gt710_reset_mode_test.py`, `python-tests:tests/gt710_runner_restore_test.py`, `python-tests:tests/gt710_stream_overflow_test.py`, `python-tests:tests/gt710_wm_fence_wait_test.py`

#### ST-GPU-BEHAVIOR: GPU behaviour checks whose fixtures or expectations drifted

- **Kind:** stale harness. **Size:** M. **Checks:** 13.
- **Cause:** Mode lists, selection scoring, verdict replay, coordinate conversion and profile records disagree with their fixtures. Each needs a code read to tell a fixture drift from a regression.
- **Fix:** Read each against its code first; fix a regression check-first, otherwise update the fixture.
- **Members:** `python-tests:tests/breengel_x86_image_test.py`, `python-tests:tests/gt710_breengel_evidence_test.py`, `python-tests:tests/gt710_cold_selection_test.py`, `python-tests:tests/gt710_completion_milestone_test.py`, `python-tests:tests/gt710_console_input_diagnostics_test.py`, `python-tests:tests/gt710_console_ribbon_test.py`, `python-tests:tests/gt710_coverage_cost_test.py`, `python-tests:tests/gt710_native_console_record_test.py`, `python-tests:tests/gt710_profile_test.py`, `python-tests:tests/gt710_quad_coordinates_test.py`, `python-tests:tests/gt710_vbios_perf_test.py`, `python-tests:tests/gt710_wm_step_test.py`, `rust-root-tests:gt710_modeset_test`

### Lane 3: desktop, UI and suites (10 clusters, 70 checks)

#### ST-INCRATE-TESTS: In-crate tests lag their own crate

- **Kind:** stale harness. **Size:** S. **Checks:** 2.
- **Cause:** `libs/bgl` test initializers lack the `handed` field ffe3b44d added; `scripts/metal/efi-stub` tests use `libbreenix`, which is not one of its dependencies.
- **Fix:** Update the initializers; give efi-stub's test the dependency or drop the use.
- **Members:** `rust-crates:libs/bgl`, `rust-crates:scripts/metal/efi-stub`

#### ST-ROOT-UI-CENSUS: Root-package UI censuses and seams drifted

- **Kind:** stale harness. **Size:** M. **Checks:** 15.
- **Cause:** Structure tests count or match bwm, window and input source shapes (`take_while(|e| w.ring.try_push(*e))` in two of them), and seam tests include production UI files whose module tree grew (`render_requirements` c48b19b9, `pace`, `hit_content`, `SessionHandle`, `breengel::tree` 802dd748). `libs/libbreenix --features std` fails in its `bwm_core_input` seam.
- **Fix:** Re-derive each count from the code it guards and fix the seams' stubs; where a census only restates source text, replace it with a behavioural check.
- **Members:** `rust-crates:libs/libbreenix`, `rust-root-tests:bwm_input_backlog_structure`, `rust-root-tests:bwm_launch_points`, `rust-root-tests:bwm_shutdown`, `rust-root-tests:bwm_structure`, `rust-root-tests:console_read_structure`, `rust-root-tests:init_desktop_structure`, `rust-root-tests:input_replay_worker`, `rust-root-tests:input_stream_structure`, `rust-root-tests:ui_capture_app`, `rust-root-tests:ui_captures`, `rust-root-tests:ui_click_target`, `rust-root-tests:ui_pointer_script`, `rust-root-tests:window_hit_test`, `rust-root-tests:window_input_backpressure_structure`

#### CD-GUSKIT-SIGSYS: Guskit's native dispatch test dies on SIGSYS

- **Kind:** code defect. **Size:** M. **Checks:** 1.
- **Cause:** `tools/ui-host-tests` `guskit_dispatch` passive-input case aborts the binary with SIGSYS after its source checks pass (#3314).
- **Fix:** Find the syscall the host build issues and route it through the host seam.
- **Members:** `rust-host-crates:tools/ui-host-tests`

#### ST-UI-SOURCE-COPIES: UI, bwm, Breengel and suite harnesses compile copied slices

- **Kind:** stale harness. **Size:** L. **Checks:** 36.
- **Cause:** Same mechanism as the GPU slices, over `userspace/programs/src/bwm`, `libs/breengel`, `libs/libuitest`, `libs/libbui` and the suites. Their stub crate lists lack `libbreenix`, `libuitest`, `breenix_suite`, `session_dialog` (eaf8166b) and modules such as `startup` (d8f06935) and `messages` (0fc12d5c).
- **Fix:** Port each to `tools/ui-host-tests` with one shared stub set, deleting the slice.
- **Members:** `python-tests:tests/bwm_check_storage_test.py`, `python-tests:tests/bwm_completed_frame_timing_test.py`, `python-tests:tests/bwm_input_buffer_test.py`, `python-tests:tests/bwm_memory_bound_test.py`, `python-tests:tests/bwm_prompt_report_test.py`, `python-tests:tests/demos_resize_geometry_test.py`, `python-tests:tests/guskit_canvas_redraw_test.py`, `python-tests:tests/guskit_picker_render_test.py`, `python-tests:tests/guskit_session_title_test.py`, `python-tests:tests/guskit_sharegone_order_test.py`, `python-tests:tests/input_watermark_order_test.py`, `python-tests:tests/smbfsd_idle_memory_test.py`, `python-tests:tests/stage_boundary_test.py`, `python-tests:tests/suite_outcome_memory_test.py`, `python-tests:tests/ui_canonical_test.py`, `python-tests:tests/ui_capture_test.py`, `python-tests:tests/ui_case_phases_test.py`, `python-tests:tests/ui_config_isolation_test.py`, `python-tests:tests/ui_control_watchdogs_test.py`, `python-tests:tests/ui_stored_frames_test.py`, `python-tests:tests/ui_teardown_trace_test.py`, `python-tests:tests/uitest_arena_test.py`, `python-tests:tests/uitest_capture_busy_test.py`, `python-tests:tests/uitest_collect_test.py`, `python-tests:tests/uitest_devices_runtime_test.py`, `python-tests:tests/uitest_fixture_creation_test.py`, `python-tests:tests/uitest_local_collect_test.py`, `python-tests:tests/uitest_ownership_runtime_test.py`, `python-tests:tests/uitest_pin_cache_test.py`, `python-tests:tests/uitest_startup_regression_test.py`, `python-tests:tests/uitest_startup_success_test.py`, `python-tests:tests/uitest_startup_trace_test.py`, `python-tests:tests/window_claim_end_test.py`, `python-tests:tests/window_pipeline_tail_test.py`, `python-tests:tests/wm_elapsed_test.py`, `python-tests:tests/wm_focus_release_test.py`

#### ST-UI-TEXT-PINS: UI checks pin source text that moved

- **Kind:** stale harness. **Size:** M. **Checks:** 10.
- **Cause:** As for the GPU text pins.
- **Fix:** Fold into the seam port or replace with a behavioural assertion.
- **Members:** `python-tests:tests/breengel_console_observation_test.py`, `python-tests:tests/breengel_inflight_screen_test.py`, `python-tests:tests/breengel_scale2_ownership_test.py`, `python-tests:tests/bwm_hold_deadline_test.py`, `python-tests:tests/demo_attach_probe_test.py`, `python-tests:tests/demo_review_test.py`, `python-tests:tests/loader_stack_reservation_test.py`, `python-tests:tests/suite_runner_roles_test.py`, `python-tests:tests/ui_app_control_test.py`, `python-tests:tests/vm_clock_verdict_test.py`

#### ST-UI-BEHAVIOR: UI behaviour checks whose expectation changed

- **Kind:** stale harness. **Size:** S. **Checks:** 2.
- **Cause:** Startup-failure and console-status checks expect outcomes the current code does not produce.
- **Fix:** Read each against its code first.
- **Members:** `python-tests:tests/bwm_startup_failure_test.py`, `python-tests:tests/x86_console_status_serial_test.py`

#### DEC-INPUT-COVERAGE-Q1: Input coverage still requires the absolute-device row W27 removed

- **Kind:** obsolete test (decision 13). **Size:** S. **Checks:** 1.
- **Cause:** `tests/input_driver_coverage.rs:28` requires `absolute device pending Q1` in `docs/gui/input.md`; f9c6ad06 (2026-11-06) removed the absolute-pointer case under W27.
- **Fix:** Obsolete assertion: drop that row requirement, citing W27, in its own commit. Listed as decision 13 because it removes a requirement.
- **Members:** `rust-root-tests:input_driver_coverage`

#### DEC-ENCODER-REACH: The PNG encoder is reachable from userspace programs

- **Kind:** behavior decision. **Size:** S. **Checks:** 1.
- **Cause:** See decision 7.
- **Fix:** Rule, then fix.
- **Members:** `rust-root-tests:breengel_gpu_only`

#### DEC-HOST-PTY-SIGHUP: bterm's hang-up check on a macOS host

- **Kind:** behavior decision. **Size:** S. **Checks:** 1.
- **Cause:** See decision 9.
- **Fix:** Rule, then fix.
- **Members:** `rust-root-tests:bterm_session`

#### DEC-SUITE-SETUP: Suite setup failures before the case table

- **Kind:** behavior decision. **Size:** M. **Checks:** 1.
- **Cause:** See decision 12.
- **Fix:** Rule, then fix.
- **Members:** `rust-root-tests:suite_manifests`

### Lane 4: kernel core, filesystems and libc (14 clusters, 58 checks)

#### CD-OOM-INVENTORY-ROW: #3318 added an allocation site with no OOM inventory row

- **Kind:** code defect. **Size:** S. **Checks:** 1.
- **Cause:** `kernel/src/sync/validator.rs:403` `Validator::acquire` (67312055, merged as 3a4e00cb) has no row in `docs/plans/e1-oom-inventory.json`; `kmem-host-tests` `every_runtime_allocation_site_has_an_owner` fails. Under DEV-56(2e) this belonged in #3318.
- **Fix:** Add the row with its owner and failure behaviour.
- **Members:** `rust-host-crates:tools/kmem-host-tests`

#### CD-RUSTFMT-DRIFT: Kernel files fail the rustfmt checks that guard them

- **Kind:** code defect. **Size:** S. **Checks:** 2.
- **Cause:** `kernel/src/tracing/providers/teardown.rs` and `kernel/src/task/mod.rs` differ from `rustfmt --check`.
- **Fix:** Format them in their own commit (`task/mod.rs` is not Tier 1 or 2).
- **Members:** `rust-root-tests:softirq_deferral_structure`, `rust-root-tests:teardown_rustfmt_structure`

#### CD-LOG-FORMAT: A kernel log prints a path as a byte array

- **Kind:** code defect. **Size:** S. **Checks:** 1.
- **Cause:** `console_fs_logging_test.py` finds `"sys_link: failed: {:?}", e` printing a path as bytes.
- **Fix:** Print the path as text, as the other syscall logs do.
- **Members:** `python-tests:tests/console_fs_logging_test.py`

#### ST-HOST-CRATE-MODULES: `tools/console-host-tests` lacks the `input` module `vt.rs` uses

- **Kind:** stale harness. **Size:** S. **Checks:** 1.
- **Cause:** `kernel/src/console/vt.rs:230` uses `crate::input::host::diagnostics` since 8d13629f (2026-11-14).
- **Fix:** Add the module (or its host stub) to the host crate's tree.
- **Members:** `rust-host-crates:tools/console-host-tests`

#### ST-ROOT-KERNEL-CENSUS: Kernel structure censuses no longer match the code they guard

- **Kind:** stale harness. **Size:** M. **Checks:** 9.
- **Cause:** Census and structure tests count call sites or match shapes: AHCI guard wedge calls (8, expecting 11), `inline_schedule_trampoline`'s null guard, `.scheduler_ptr`, `run_exec_smoke`, the ASID constructor, TTY input IRQ entries (2 of at least 4), the x86 boot_tests fork gate. Some are real invariant changes from the E1/E2 work.
- **Fix:** Code-first per case: decide whether the code broke the invariant (fix check-first) or the census lags (re-derive it). A count is re-derived, not bumped.
- **Members:** `rust-root-tests:block_request_lifetime_structure`, `rust-root-tests:completion_killable`, `rust-root-tests:context_restore_structure`, `rust-root-tests:coreproof_component_h_structure`, `rust-root-tests:exec_lock_order_structure`, `rust-root-tests:strand_handoff_structure`, `rust-root-tests:ttbr0_shadow_reconciliation_structure`, `rust-root-tests:tty_irq_pm_structure`, `rust-root-tests:x86_boot_tests_profile_structure`

#### ST-ROOT-SEAM-STUBS: Kernel, libc and metal seam tests lack modules their production files now use

- **Kind:** stale harness. **Size:** M. **Checks:** 14.
- **Cause:** These tests `#[path]`-include production files beside stub modules. The files now use `crate::task::park` (70c0c43a), `crate::memory`, `crate::live_flash` and `sha256`/`uefi` (efi-stub), `crt`, `raw::syscall0`, `log`, `alloc` or a second `extern crate` the stubs do not provide.
- **Fix:** Add the stubs, or have the production module take the dependency as a parameter (a seam). These are the harness style DEV-56(2b) keeps.
- **Members:** `rust-root-tests:completion_killable_runtime`, `rust-root-tests:dhcp_client`, `rust-root-tests:dispatch_strand_census_behavior`, `rust-root-tests:libc_alloc_cache`, `rust-root-tests:libc_shell_foundation_host`, `rust-root-tests:libc_termios`, `rust-root-tests:loopback_pump_structure`, `rust-root-tests:metal_breenfs_upgrade`, `rust-root-tests:metal_replace_usr_host`, `rust-root-tests:metal_replace_usr_reconcile`, `rust-root-tests:metal_slot_transaction`, `rust-root-tests:metal_userland_flash`, `rust-root-tests:subreaper_reparent`, `rust-root-tests:x86_madt_reader_bounds`

#### ST-FS-SOURCE-COPIES: Filesystem harnesses compile copied BreenFS, ext2 and UFS slices

- **Kind:** stale harness. **Size:** M. **Checks:** 9.
- **Cause:** They meet `PressureWait` (6b9ac16e), `GenerationPin` (72a7bd28, E2.5), `zero_file_tail` (def6aa59), `crate::block::BlockDevice` paths and `remount_read_only`. `tools/breenfs` includes `kernel/src/fs/breenfs/format.rs`, whose `#[cfg(test)] super::btree::measurement` hook has no `btree` in the tool crate.
- **Fix:** Port to `tools/breenfs-host-tests`/`vfs-host-tests`; give `format.rs`'s hook a seam the tool crate can satisfy.
- **Members:** `python-tests:tests/breenfs_wait_retry_test.py`, `python-tests:tests/ext2_create_io_test.py`, `python-tests:tests/ext2_orphan_bitmap_test.py`, `python-tests:tests/ext2_sparse_extension_test.py`, `python-tests:tests/namei_path_host.py`, `python-tests:tests/ufs_reclaim_host.py`, `python-tests:tests/ufs_unmount_host.py`, `python-tests:tests/watchdog_worker_test.py`, `rust-crates:tools/breenfs`

#### ST-FS-TEXT-PINS: Filesystem checks pin moved text

- **Kind:** stale harness. **Size:** S. **Checks:** 6.
- **Cause:** As above.
- **Fix:** Port or replace.
- **Members:** `python-tests:tests/breenfs_commit_preemption_test.py`, `python-tests:tests/breenfs_orphan_observation_test.py`, `python-tests:tests/ext2_mount_data_io_test.py`, `python-tests:tests/ext2_removal_pressure_test.py`, `python-tests:tests/libc_busybox_install_test.py`, `python-tests:tests/persistent_namespace_host.py`

#### ST-FS-BEHAVIOR: Filesystem fixture checks fail

- **Kind:** stale harness. **Size:** S. **Checks:** 2.
- **Cause:** `breenfs_unmount_host` reports `existing UFS path changed`; the statfs fixture builder panics.
- **Fix:** Read each against its code first.
- **Members:** `python-tests:tests/breenfs_unmount_host.py`, `python-tests:tests/vfs_statfs_fixture_test.py`

#### ST-CORE-SOURCE-COPIES: Kernel-core Python harnesses compile copied slices

- **Kind:** stale harness. **Size:** M. **Checks:** 9.
- **Cause:** Block, serial, canvas and libc slices meet the E2 block I/O rule (`IoContext`, `NOT_SLEEPABLE_ERROR`, `WaitBy`, 547f6c9d), `task::park` (70c0c43a), `crate::tracing` and `Ownership::acquire_ordered`.
- **Fix:** Port to the matching `tools/*-host-tests` crate or a root seam test.
- **Members:** `python-tests:tests/ahci_completion_timeout_test.py`, `python-tests:tests/canvas_wait_test.py`, `python-tests:tests/input_pressure_test.py`, `python-tests:tests/libc_stdlib_host.py`, `python-tests:tests/qemu_pci_ecam_test.py`, `python-tests:tests/serial_arm_order_test.py`, `python-tests:tests/serial_tx_drain_test.py`, `python-tests:tests/virtio_blk_pci_driver_test.py`, `python-tests:tests/virtio_block_timeout_test.py`

#### DEC-TEARDOWN-CENSUS: Four teardown census cases wait on decisions 1-4

- **Kind:** behavior decision. **Size:** S. **Checks:** 1.
- **Cause:** See decisions 1-4.
- **Fix:** Rule, then fix.
- **Members:** `rust-root-tests:teardown_structure`

#### DEC-BLOCK-CACHE-OOM: The block cache aborts under the ext2 FIFO OOM check

- **Kind:** behavior decision. **Size:** M. **Checks:** 1.
- **Cause:** See decision 5.
- **Fix:** Rule, then fix.
- **Members:** `rust-host-crates:tools/ipc-host-tests`

#### DEC-BARE-COREPROOF: `boot_tests,coreproof` with no component does not compile

- **Kind:** behavior decision. **Size:** S. **Checks:** 1.
- **Cause:** See decision 6.
- **Fix:** Rule, then fix.
- **Members:** `kernel-arm64:boot_tests,coreproof`

#### DEC-X86-ENOSYS-FB: x86's ENOSYS stub set now includes the framebuffer calls

- **Kind:** behavior decision. **Size:** S. **Checks:** 1.
- **Cause:** See decision 8.
- **Fix:** Rule, then fix.
- **Members:** `rust-root-tests:green_program_envelope_structure`

## Behavior decisions for the coordinator

Each one stops a fix lane until it is ruled. The six decisions in the #3315 inventory are items 1-5
and 12 (its sixth, the staged-input probes, is now the `IN-TOOL-ARGS` and `IN-ARTIFACTS` clusters).
Items 6-11 and 13-16 are new.

1. **Reclamation at an ARM64 blocked handoff** (`teardown_structure`,
   `external_schedule_from_kernel_calls_keep_reclamation_off_blocked_handoffs`). The census says
   `external scheduler callers must immediately reclaim`. `kernel/src/task/waitqueue.rs:293`
   `switch_while_blocked` deliberately runs no deferred reclamation: its comment says reclamation
   takes locks, and the blocked state is already published with preemption released. The completion
   wait does reclaim. *Recommendation:* keep reclamation off blocked handoffs, as the test's own name
   says. Make the census recognise a blocked handoff by its published-blocked state and exempt it, and
   check the completion wait against the same rule code-first.
2. **Static locks taken in drop paths** (`drop_body_static_locks_are_irqsafe_by_derived_census`).
   `impl Drop for WritableOwner` locks `WRITABLE_OWNERS` (`kernel/src/fs/breenfs/vfs.rs:340`, a bare
   `Mutex<Vec<usize>>`). `kernel/src/fs/flock.rs:63-64` has the same pattern for `FILES` and
   `DEFERRED`. *Recommendation:* #3318 added `sync::IrqSafeMutex` and the lock validator, so convert
   the three to the IRQ-safe type. That adds an interrupt mask around each registry update and removes the class, rather
   than an audit of the IRQ-masked paths that drop these objects.
3. **Reparenting across retained tombstones** (`keyed_row_lookups_go_through_the_tombstone_predicates`).
   `kernel/src/process/manager.rs:493` `reparent_children_to_init` walks ancestors with a raw keyed
   lookup, so it follows a retained tombstone's parent link. The live-row predicate would end the
   walk at the tombstone. *Recommendation:* let ancestry follow a tombstone's parent link (the
   ancestry is a fact about the past) but not choose the tombstone as the reaper. Name that as its
   own predicate the census accepts.
4. **The GT 710 clock failure string** (`box_leak_box_new_census_is_empty_and_nonvacuous`).
   `kernel/src/gpu/gk208/production.rs:47` leaks a boxed string per failed attempt
   (`Box::leak(reason.into_boxed_str())`). *Recommendation:* carry the reason as a fixed enum or a
   fixed-capacity buffer in the outcome record. The census stays empty and repeated attempts leak 0 bytes.
5. **The block cache under allocation failure** (`ipc-host-tests`,
   `allocation::ext2_fifo_oom_precedes_disk_changes`). `kernel/src/block/cache.rs:579` `finish`
   allocates infallibly (`Arc::new`, LRU and snapshot entries) after a successful read. Under the
   check's budget allocator it aborts the whole test binary (`memory allocation of 280 bytes
   failed`, SIGABRT). *Recommendation:* make `finish`'s allocations fallible. On failure it returns
   ENOMEM before publishing into the cache, so the read's data is dropped and the cache stays
   consistent, as the E1 OOM inventory asks. Separately, make the host test's budget allocator
   per-thread so one case's exhaustion cannot abort the others.
6. **The bare `boot_tests,coreproof` profile** (`kernel-arm64:boot_tests,coreproof`). With no
   `coreproof_component_*` feature, `kernel/src/proof/rng.rs:44` imports `SiteId` and the site list from
   `sites`, which only a component defines. `docker/qemu/run-coreproof-gate.sh` refuses
   a run without one: its component `case` exits with an error for any value but A, C or H.
   *Recommendation:* add a `compile_error!` naming the missing component feature, and drop the bare
   row from the runner's profile list, since it is not a buildable profile.
7. **The PNG encoder reachable from userspace programs** (`breengel_gpu_only`). `libs/libuitest`
   depends on `libimg-encode` (since d6fc5fd6, 2026-11-07), and
   `userspace/programs` depends on `libuitest`. That makes the encoder reachable beyond ruling B26's
   suite allowance. Three upload sites are also outside `Texture::from_decoded` and `fixture_upload`
   (`userspace/programs/src/probe.rs`, twice, and `libs/libbreenix/src/suite_intent.rs`).
   *Recommendation:* put libuitest's encoding behind a feature only the suites enable, so the guard
   keeps its meaning. Route the three uploads through the two allowed constructors, or list them as
   reviewed exceptions.
8. **x86's ENOSYS stub set** (`green_program_envelope_structure`). `kernel/src/syscall/handler.rs:497-503`
   dispatches `FbInfo`, `FbDraw` and `FbMmap` only in testing kernels, since 1508c9ee ("Preserve
   framebuffer dispatch in testing kernels"). Production x86 kernels stub them as ENOSYS, and the
   census pins the stub set at `[GetTime]`. *Recommendation:* if production x86 is meant to have no
   framebuffer syscalls (the desktop draws through the GPU path), accept the 4-stub set and cite
   1508c9ee in the census. Otherwise restore the dispatch.
9. **bterm's hang-up check on a macOS host** (`bterm_session`). The test opens a host pty with
   `setsid` and expects the shell to exit 73 on SIGHUP when the tab closes. It exits 0 on macOS.
   *Recommendation:* assert the hang-up through bterm's own close path with a fake session (a
   seam), not through the host kernel's pty semantics. Until then it is host-dependent, not a Breenix
   result.
10. **QEMU's user-network gateway in a metal tool** (`metal_tools_test.py`,
    `test_tools_carry_no_site_values`). The check flags `10.0.2.2` in `scripts/metal/transfer-hostssh`.
    That is QEMU's documented user-mode network gateway, not a site value. *Recommendation:*
    allowlist the QEMU user-network constants by name, with a comment saying where they come from.
    Keep refusing any other numeric address.
11. **libbreenix-libc's host `cargo test`** (`rust-crates:libs/libbreenix-libc`). The crate defines a
    panic handler and the C entry, and `tests/libc_termios.rs` says its unit tests cannot run in
    their own crate. The `tests/libc_*` harnesses run them. *Recommendation:* list it as not
    host-testable in the runner, naming those harnesses, rather than reshaping the crate.
12. **Suite setup failures before the case table** (`suite_manifests`). The manifest check reports
    `setup can panic` for the console and GPU suites, and an unproven setup `println` for BreenGL.
    It also refuses `.with_case_observer(...)` in the d1 and self-host suites. *Recommendation:* a
    setup failure prints one `SUITE <id> SETUP FAIL` record and exits before the table, so a setup
    failure is an observable outcome. Teach the parser the case-observer form, which the suites use
    on purpose.
13. **Input coverage's absolute-device row** (`input_driver_coverage`, `DEC-INPUT-COVERAGE-Q1`).
    `tests/input_driver_coverage.rs:28` requires the row `absolute device pending Q1` in
    `docs/gui/input.md`. f9c6ad06 (2026-11-06) removed that case under W27. *Recommendation:* drop
    the requirement, citing W27, in its own commit. That is an obsolete assertion, but it removes a
    requirement, so it is listed here.
14. **Sparse copies on the host filesystem** (`persistent_migrate_test.py:91`). The check asserts
    `st_blocks * 512 < st_size` for a copied sparse file. On this host's APFS the copy reports
    1,052,672 allocated bytes for a 1,048,578-byte file. *Recommendation:* assert the holes with
    `SEEK_HOLE`/`SEEK_DATA`, which say where the data is, instead of the allocation size, which
    the host filesystem rounds.
15. **`tests/busybox_diff_test.py` (clean room).** It extracts BusyBox's `editors/diff.c` from the
    vendored archive, applies `vendor/busybox/patches/diff-normal-format.patch`, cuts out the engine
    and compiles it into a host program. That reads BusyBox source. *Recommendation:* delete it. The
    patch's behaviour (normal-format diff output) can be checked by running the built BusyBox
    `diff` binary as a black-box oracle against POSIX's description of the format, which DEV-56(2c)
    allows.
16. **32 unbuilt kernel features.** No build script names the ret, resume and eret PC oracles,
    `lr_poison_oracle`, the 8 coreproof mutations, the 4 capture self-test budget mutations, the 3
    `test_*` faults, `receipt_drop_test`, `usb_pointer_replay` or the 4 `force_*` knobs, so they
    rot unseen. *Recommendation:* add each as a single-feature profile (with `boot_tests` where it
    requires it) to the runner (32 more builds; this run's 57 kernel builds averaged 52 s), and delete any that
    fail to build and have no owner.

## DEV-91 lane A follow-up, 2026-11-29

The clean origin/main baseline was `cb4305f32ff65e823647c6e3dea156757759e877`.
The standing host runner finished 1,392 counted commands with 1,166 passing,
172 failing and 54 skipped. One uncounted root preparation build also failed.
The progress log is `target/host-debt-20261129/baseline.log`. Its report and
per-command diagnostics are `baseline.md` and `baseline/` in the same directory. The 39 ARM64 build skips cite the two ELFs missing after
`inputs:arm64-test-programs` failed. The final selection checks staging itself
and leaves those profile results at their baseline status.

The failures below are the current instances of the historical clusters. A
cluster absent from the table had zero failures among its historical members in
this baseline. New names group failures introduced or exposed since the inventory.
`target/host-debt-20261129/final-checks.txt` records the scoped final selection.
The scoped results are in `target/host-debt-20261129/final.md`. The 51 selected
commands had 50 passes and one named skip, including 49 confirmed repairs
from the baseline. Only changed checks were rerun after subsequent fixes.

### Fixture and host-driver resolutions

- The BreenGL mode-one scorer now passes the board's full mode catalogue into
  the snapshot validator. Catalogue index 1 is the preferred native raster and
  the admission predicate still requires the captured mode ID set to equal `{1}`.
  Its viewport rejection control changes the height to 800 because the old
  edit to 1024 was identical to the valid mode-one witness.
- Console ribbon fixtures assert the same bitmap inside the fallible result.
  The boundaries check uses the production module's public serial views.
  Boot serial keeps the first start boundary, and the timed serial view moves
  only after a new valid start. Both lap assertions remain.
- The GPU quota fixtures supply the fallible process-row method and the ctxctl
  check compares the same two status words using the fixed array returned by
  production. The clock fixture uses production diagnostic formatting and
  hashing, with host memory for the read-only BAR. The batch fixture models
  abandoned waiters in the receipt table and requires 256 outstanding request
  records to remain available for retirement.
- Input bindings use the two-device registration call and model retry as EAGAIN.
  ENOMEM takes a different production path that retires a physical report and
  publishes loss. The compositor admission fixture exercises admission at the
  original call count and a separate first-presentation delay.
- The WM timing fixtures model acknowledged pointer submissions independently
  of delivery so their original reporting and FIFO checks still use the
  production focus operation. The window-loss fixture supplies the new tree and
  trace fields and verifies clearing the tree before wakeup.
- ARM64 staging supplies the cleaned private archive path to the build script,
  which already reads `BREENIX_LIBC_ARCHIVE`. The check-first unit fixture rejects
  inheriting a different archive from the environment.
- TCP's gap allocation fixture uses production packet fragments, leaves enough
  span capacity to stage the first uncovered piece, and sweeps allocation
  failure positions until it observes a clean insert. The previous allocation
  count came from copying payloads, which now share frame references.
- DEV-60(15) replaces the excluded BusyBox source-extracting test with a
  black-box check of the POSIX normal format, other output modes, and operand
  errors. The host check uses the existing offline ARM64 Linux Docker path and
  the staged Breenix `userspace/programs/aarch64/libc-busybox.elf` because the
  intended native build is unavailable on this Mac. The `alpine:latest` image
  must already be local, and `BREENIX_BUSYBOX_BIN` can select a native patched
  binary when running the check as an unprivileged user.
  The CLI's quiet summary and directory/basename lookup replace the old
  internal-call fixtures because the oracle now enters through the public
  applet.
  [POSIX diff(1p)](https://www.man7.org/linux/man-pages/man1/diff.1p.html)

### Protected lane B checks

- BreenFS and name lookup checks include `breenfs_commit_preemption_test.py`,
  `breenfs_corrupt_fixture_test.py`, `breenfs_mount_lock_test.py`,
  `breenfs_wait_retry_test.py`, `ext2_mount_data_io_test.py`,
  `file_map_orphan_cache_test.py`, `free_count_differential_test.py`,
  `ext2_lock_structure`, `fs_backend_boundary_structure` and
  `tools/regular-read-host-tests`. The corruption fixture's observed failure
  was a wall-clock limit during the baseline. Its limit remains in force.
- Process and signal checks include `bwm_shutdown`, `console_read_structure` and its shared
  `blocking_fd_eagain_structure` census, `context_restore_structure`,
  `fork_lock_order_structure`, `gt710_window_lifetime_test.py`,
  `mmap_floor_structure`, `process_group_host.py`,
  `procfs_receive_lookup_host.py`, `teardown_structure` and
  `tty_irq_pm_structure`. The compositor shutdown and GPU lifetime checks
  splice or census the protected process lifecycle. The console and TTY
  censuses cover the process descriptor or manager path.
- `tools/breenfs-host-tests`, `tools/vfs-host-tests` and
  `tools/breenfs` passed on origin/main. Protection applies regardless of
  baseline outcome.

### Kernel-source and disputed expectations

- `kernel-x86:block_fence_inject` fails in the feature-selected block probe
  because it calls `hardware_disk`, `read_block` and `write_block` on a
  vector of block devices. The three DEV-60(16) x86 mutation profiles
  `test_divide_by_zero`, `test_invalid_opcode` and `test_page_fault` reference an unavailable
  `test_exit_qemu` symbol in feature-selected kernel code. They stay listed.
- `tools/kmem-host-tests` reports uncovered runtime allocations in
  `TcpConnection::queue_tx`, `TcpConnection::receive_payload` and
  `tcp_prepare_stream`, plus ten absent inventory rows. Updating the inventory
  alone would leave the allocation invariant failing. `net_lock_structure`
  flags the production IRQ restore path, and `sync_lock_types_structure`
  reports raw production locks. These require source follow-up.
- `boot_progress_test.py` finds the real blanket case limit in
  `suite_network_shares.rs` and the obsolete allowance name
  `proof/clean-passes` in the shared runner. Both rules still fail.
- `breengel_gpu_only` still finds the encoder in the Gus Kit file-save path.
  DEV-60(7) permits a suite-only encoder feature. The installed app's save
  route requires an explicit custody decision, so the restriction stays.
- `gpu_observation` matches `try_reserve_exact` in
  `display_crc_summary`, which copies diagnostic text rather than pixel
  staging. The source range currently includes both functions. The assertion
  stays red for a corrected readback-only oracle.
- `gt710_core_modes_test.py` requires a heap-owned `Vec<abi::Mode>` and
  an eager clone of the built-in catalogue. `display::State` now borrows the
  panel catalogue with `Cow` and still publishes the native catalogue.
  The representation requirement stays red.
- `sdk_isolation` matches historical Markdown references to the SDK builder
  in this plan and the E6 plan. Those references do not invoke the SDK.
  The check stays red pending a decision about the documentation scan.
- The shared display restore fixture starts at the old typed `SetMode`
  binding. The production function now decodes both legacy and detailed
  requests and uses fallible mode transitions. A source needle change would
  strand the ownership and console controls on stale fixtures.
  `gt710_display_restore_test.py`, `gt710_owner_mode_restore_test.py`,
  `breengel_console_observation_test.py` and
  `breengel_scale2_ownership_test.py` remain open for a shared production seam.

### Baseline and scoped outcomes by cluster

| Cluster | Baseline failures | Verified repaired | Remaining baseline failures |
| --- | ---: | ---: | ---: |
| `ST-GPU-BEHAVIOR` | 1 | 1 | 0 |
| `ST-GPU-SOURCE-COPIES` | 47 | 11 | 36 |
| `ST-GPU-TEXT-PINS` | 16 | 3 | 13 |
| `ST-GT710-SUITE-FIXTURES` | 1 | 1 | 0 |
| `DEC-ENCODER-REACH` | 1 | 0 | 1 |
| `ST-ROOT-UI-CENSUS` | 3 | 1 | 2 |
| `ST-UI-BEHAVIOR` | 1 | 1 | 0 |
| `ST-UI-SOURCE-COPIES` | 3 | 3 | 0 |
| `ST-UI-TEXT-PINS` | 3 | 1 | 2 |
| `ST-LAUNCHER-FIXTURES` | 1 | 0 | 1 |
| `ST-PY-IMPORT-PATH` | 1 | 0 | 1 |
| `CD-OOM-INVENTORY-ROW` | 1 | 0 | 1 |
| `DEC-TEARDOWN-CENSUS` | 1 | 0 | 1 |
| `ST-CORE-SOURCE-COPIES` | 3 | 0 | 3 |
| `ST-FS-SOURCE-COPIES` | 1 | 0 | 1 |
| `ST-FS-TEXT-PINS` | 2 | 0 | 2 |
| `ST-ROOT-KERNEL-CENSUS` | 2 | 0 | 2 |
| `ARM64-HOST-STAGING` | 1 | 1 | 0 |
| `BLOCK-CURRENT-HOST-BINDINGS` | 2 | 0 | 2 |
| `BUILD-FEATURE-PROFILES` | 4 | 0 | 4 |
| `GPU-CURRENT-HOST-BINDINGS` | 28 | 8 | 20 |
| `NETWORK-HOST-BINDINGS` | 4 | 3 | 1 |
| `OTHER-CURRENT-CHECKS` | 18 | 0 | 18 |
| `SERIAL-AND-TASK-HOST-BINDINGS` | 3 | 2 | 1 |
| `TOOLCHAIN-CURRENT-FIXTURES` | 3 | 0 | 3 |
| `UI-CURRENT-HOST-BINDINGS` | 21 | 13 | 8 |
| **Total** | **172** | **49** | **123** |

Failures outside the final selection remain at their baseline result. The list
includes stale harnesses still awaiting a production seam, as well as the
protected and source-level cases described above.

- `ST-GPU-SOURCE-COPIES` has 36 unselected failures.
  - `python-tests:tests/gt710_batch_progress_test.py`
  - `python-tests:tests/gt710_c1_test.py`
  - `python-tests:tests/gt710_ce_pause_test.py`
  - `python-tests:tests/gt710_console_trace_lock_test.py`
  - `python-tests:tests/gt710_contexts_orchestration_test.py`
  - `python-tests:tests/gt710_core_adapter_test.py`
  - `python-tests:tests/gt710_core_ownership_test.py`
  - `python-tests:tests/gt710_crc_ordering_test.py`
  - `python-tests:tests/gt710_display_evidence_test.py`
  - `python-tests:tests/gt710_frame_retirement_test.py`
  - `python-tests:tests/gt710_gr_two_channel_test.py`
  - `python-tests:tests/gt710_icons_admission_test.py`
  - `python-tests:tests/gt710_logical_mode_path_test.py`
  - `python-tests:tests/gt710_native_install_test.py`
  - `python-tests:tests/gt710_native_update_test.py`
  - `python-tests:tests/gt710_output_perturb_test.py`
  - `python-tests:tests/gt710_present_retirement_test.py`
  - `python-tests:tests/gt710_probe_console_test.py`
  - `python-tests:tests/gt710_readback_fence_wait_test.py`
  - `python-tests:tests/gt710_reset_retirement_test.py`
  - `python-tests:tests/gt710_restart_state_test.py`
  - `python-tests:tests/gt710_retained_acceptance_test.py`
  - `python-tests:tests/gt710_runtime_upload_test.py`
  - `python-tests:tests/gt710_scanout_extent_test.py`
  - `python-tests:tests/gt710_session_present_failure_test.py`
  - `python-tests:tests/gt710_stall_snapshot_test.py`
  - `python-tests:tests/gt710_submitted_receipt_test.py`
  - `python-tests:tests/gt710_trap_ack_capture_test.py`
  - `python-tests:tests/gt710_upload_cost_test.py`
  - `python-tests:tests/gt710_upload_lifetime_test.py`
  - `python-tests:tests/gt710_window_lifetime_test.py`
  - `python-tests:tests/gt710_worker_fence_wait_test.py`
  - `python-tests:tests/ns7_acceptance_test.py`
  - `python-tests:tests/screen_evidence_test.py`
  - `python-tests:tests/screen_lifecycle_test.py`
  - `python-tests:tests/screen_supervision_test.py`
- `ST-GPU-TEXT-PINS` has 13 unselected failures.
  - `python-tests:tests/console_gpu_owner_path_test.py`
  - `python-tests:tests/gpu_expect_test.py`
  - `python-tests:tests/gt710_display_restore_test.py`
  - `python-tests:tests/gt710_fifo_present_test.py`
  - `python-tests:tests/gt710_latched_observation_test.py`
  - `python-tests:tests/gt710_observation_path_test.py`
  - `python-tests:tests/gt710_owner_mode_restore_test.py`
  - `python-tests:tests/gt710_present_acceptance_test.py`
  - `python-tests:tests/gt710_present_test.py`
  - `python-tests:tests/gt710_reset_mode_test.py`
  - `python-tests:tests/gt710_runner_restore_test.py`
  - `python-tests:tests/gt710_stream_overflow_test.py`
  - `python-tests:tests/gt710_wm_fence_wait_test.py`
- `DEC-ENCODER-REACH` has 1 unselected failure.
  - `rust-root-tests:breengel_gpu_only`
- `ST-ROOT-UI-CENSUS` has 2 unselected failures.
  - `rust-root-tests:bwm_shutdown`
  - `rust-root-tests:console_read_structure`
- `ST-UI-TEXT-PINS` has 2 unselected failures.
  - `python-tests:tests/breengel_console_observation_test.py`
  - `python-tests:tests/breengel_scale2_ownership_test.py`
- `ST-LAUNCHER-FIXTURES` has 1 unselected failure.
  - `python-tests:tests/boot_progress_test.py`
- `ST-PY-IMPORT-PATH` has 1 unselected failure.
  - `rust-root-tests:sdk_isolation`
- `CD-OOM-INVENTORY-ROW` has 1 unselected failure.
  - `rust-host-crates:tools/kmem-host-tests`
- `DEC-TEARDOWN-CENSUS` has 1 unselected failure.
  - `rust-root-tests:teardown_structure`
- `ST-CORE-SOURCE-COPIES` has 3 unselected failures.
  - `python-tests:tests/ahci_completion_timeout_test.py`
  - `python-tests:tests/input_pressure_test.py`
  - `python-tests:tests/virtio_blk_pci_driver_test.py`
- `ST-FS-SOURCE-COPIES` has 1 unselected failure.
  - `python-tests:tests/breenfs_wait_retry_test.py`
- `ST-FS-TEXT-PINS` has 2 unselected failures.
  - `python-tests:tests/breenfs_commit_preemption_test.py`
  - `python-tests:tests/ext2_mount_data_io_test.py`
- `ST-ROOT-KERNEL-CENSUS` has 2 unselected failures.
  - `rust-root-tests:context_restore_structure`
  - `rust-root-tests:tty_irq_pm_structure`
- `BLOCK-CURRENT-HOST-BINDINGS` has 2 unselected failures.
  - `python-tests:tests/ahci_completion_ring_test.py`
  - `python-tests:tests/virtio_blk_mmio_driver_test.py`
- `BUILD-FEATURE-PROFILES` has 4 unselected failures.
  - `kernel-x86:block_fence_inject`
  - `kernel-x86:test_divide_by_zero`
  - `kernel-x86:test_invalid_opcode`
  - `kernel-x86:test_page_fault`
- `GPU-CURRENT-HOST-BINDINGS` has 20 unselected failures.
  - `python-tests:tests/console_binding_fence_test.py`
  - `python-tests:tests/gpu_context_creation_cleanup_test.py`
  - `python-tests:tests/gpu_context_sync_lifetime_test.py`
  - `python-tests:tests/gpu_dma_owner_test.py`
  - `python-tests:tests/gpu_mask_attribution_test.py`
  - `python-tests:tests/gpu_native_fence_test.py`
  - `python-tests:tests/gpu_progress_readback_test.py`
  - `python-tests:tests/gpu_window_context_test.py`
  - `python-tests:tests/gt710_allocation_failure_test.py`
  - `python-tests:tests/gt710_blend_scratch_test.py`
  - `python-tests:tests/gt710_c2_test.py`
  - `python-tests:tests/gt710_core_modes_test.py`
  - `python-tests:tests/gt710_draw_orchestration_test.py`
  - `python-tests:tests/gt710_heap_boundary_test.py`
  - `python-tests:tests/gt710_image_initialization_test.py`
  - `python-tests:tests/gt710_native_dispatch_test.py`
  - `python-tests:tests/gt710_reprobe_images_test.py`
  - `python-tests:tests/gt710_vblank_test.py`
  - `python-tests:tests/gt710_window_residency_test.py`
  - `rust-root-tests:gpu_observation`
- `NETWORK-HOST-BINDINGS` has 1 unselected failure.
  - `rust-root-tests:net_lock_structure`
- `OTHER-CURRENT-CHECKS` has 18 unselected failures.
  - `python-tests:tests/breenfs_corrupt_fixture_test.py`
  - `python-tests:tests/breenfs_mount_lock_test.py`
  - `python-tests:tests/file_map_orphan_cache_test.py`
  - `python-tests:tests/free_count_differential_test.py`
  - `python-tests:tests/process_group_host.py`
  - `python-tests:tests/procfs_receive_lookup_host.py`
  - `python-tests:tests/rustiness_regressions_test.py`
  - `rust-host-crates:tools/regular-read-host-tests`
  - `rust-root-tests:blocking_fd_eagain_structure`
  - `rust-root-tests:ext2_lock_structure`
  - `rust-root-tests:fork_lock_order_structure`
  - `rust-root-tests:fs_backend_boundary_structure`
  - `rust-root-tests:mmap_floor_structure`
  - `rust-root-tests:park_contract_structure`
  - `rust-root-tests:pipe_fifo_blocking_structure`
  - `rust-root-tests:repo_symlink_hygiene`
  - `rust-root-tests:sync_lock_types_structure`
  - `rust-root-tests:unix_stream_blocking_structure`
- `SERIAL-AND-TASK-HOST-BINDINGS` has 1 unselected failure.
  - `python-tests:tests/xhci_procfs_x86_test.py`
- `TOOLCHAIN-CURRENT-FIXTURES` has 3 unselected failures.
  - `python-tests:tests/rustc_image_stage_test.py`
  - `python-tests:tests/selfhost_source_trees_test.py`
  - `python-tests:tests/toolchain_image_prefix_test.py`
- `UI-CURRENT-HOST-BINDINGS` has 8 unselected failures.
  - `python-tests:tests/bwm_repeat_ledger_test.py`
  - `python-tests:tests/input_outcome_query_test.py`
  - `python-tests:tests/input_registration_test.py`
  - `python-tests:tests/prelatch_observations_test.py`
  - `python-tests:tests/suite_panel_storage_test.py`
  - `python-tests:tests/x86_stage_control_test.py`
  - `rust-root-tests:suite_result_records`
  - `rust-root-tests:ui_input_authority`
## DEV-115 lane B follow-up, 2026-11-30

The [fresh baseline](host-checks-inventory-20261130.md) records the single guarded run against
`75bcc40e3`, with each failing command and its lane. Keep earlier run counts tied to their own
heads. The baseline's commands and logs live in `target/host-checks/results` in the lane worktree.

### Repairs and DEV-39(2) details

| Cluster | Resolution |
| --- | --- |
| Process lifecycle | `process_group_host.py` uses the production child list and row-map predicates, because #3382 moved adoption into `settle_exit_children` and DEV-60(3) distinguishes retained ancestry from adoption eligibility. |
| Compositor spawn | The bwm fixture runs both fallible spawn paths and the signal initializer in `try_with_fd_table`, because #3371 and #3385 changed the loader boundary and #3382 reserves a child node before publishing the row. |
| Memory advice | The MADV_DONTNEED check follows the two passes and their failure propagation with the new signature, because #3375 resolves the current address space inside `dontneed_pass`. |
| Blocking descriptors | The shared census reads the fallible scratch allocator's actual error path, because #3346 moved device staging into `regular_read::zeroed`. The console open census checks reservation errors, the slave-open ordering and slot rollback, because #3346 made slot reservation fallible. |
| UI input authority | The startup check follows `serve` into `queue_ready` and verifies it publishes on the protected channel, because #3335 extracted the Ready message into that helper. |
| Futex teardown | The census asserts the queue and owner indexes under their original single lock, because #3346 replaced the tree-backed indexes with indexes that reserve room before publishing. |

### Still open

- `teardown_structure` also reports `Box::leak` in the BreenFS host dirty-pool and decoded-node
  backing. That is lane A's case.
- The pipe/FIFO census also has independent failures around descriptor identity, release and row
  custody. The baseline lists these with the shared console census failure.
- `gt710_window_lifetime_test.py` first fails extracting the former `Process::mapped_bytes` method.
  The fixture still stores VMAs and limits on a process row, and #3375 moved accounting to the
  address space. A follow-up needs to model image replacement at that boundary and retain the
  receipt and remnant lifetime checks.
- `sync_lock_types_structure` reports the raw packet-pool provisioning lock and the pipe witness
  spelling its backing lock type. The follow-up needs to resolve the provisioning lock contract
  and the pipe observer's lock boundary.
- The inventory lists the remaining storage, GPU, suite, toolchain and kernel-profile failures.
  Keep the open representation and custody decisions on #3314 and the ledger.

### Scoped verification

The guarded runner selected nine commands from the affected clusters. Seven passed
outright. The console cases passed in all three importers of the shared census.
`teardown_structure` passed 113 cases, including the futex case, with one lane A case
remaining. `pipe_fifo_blocking_structure` passed 16 cases and retained its five
independent baseline failures. The full baseline was run once, and only the fixture
commands whose inputs changed during repair were retried. The selected logs are in
`target/host-checks/dev115/final/`. Both runs logged zero guard refusals.

## DEV-116 lane B follow-up, 2026-11-30

| Ruling | Resolution and DEV-39(2) details |
| --- | --- |
| DEV-116(1) | Network init reserves frames through private builders and hands a finished pool to TCP and to the VirtIO MMIO device. VirtIO MMIO keeps its partial-allocation and queue-depth fallback, and waits to program the data queues until the receive pool and spare capacity have been provisioned. The slot array has boot lifetime because frame handles cross the TCP and DMA boundaries independently of the pool. |
| DEV-116(2) | The boot-only IPC accessor snapshots a writer's membership and occupancy under the pipe buffer lock. The syscall still checks descriptor identity and snapshots scheduler state after the pipe accessor returns. |
| DEV-116(3) | Gus Kit's `guskit/files.rs::encode` already calls `libimg-encode` directly. Commit `565bb411c` had already made the `libuitest` edge optional and gated it by `suite-artifacts`. The guard permits one direct call in that named function, checks the suite feature edge and keeps the B26 upload restrictions. The UI diagnosis fixture now encodes its reference through its feature-gated suite entry point because the diagnosis module lives outside the guard's suite paths. |
| DEV-116(4) | `gt710_core_modes_test.py` runs the production mode queries and native install code with modeled hardware. It checks the published dimensions and scales, including extension slots, and re-queries after the detected table goes out of scope, after a refused second install, and after resetting to the built-in table. No address-space stand-in is needed because these paths operate on display state and copy ABI records. `gt710_window_lifetime_test.py` is a separate exit and remnant fixture and still needs the E2.8 address-space seam. |
| DEV-116(5) | The SDK isolation guard accepts non-executable Markdown prose and scans build inputs and tracked generated code. The E6 sysroot builder had a real dependency on an SDK shell helper, so the two builders now share the same archive marker check outside the SDK tree. |
| DEV-116(6) | The compositor shutdown check searches `Process::try_new` for the call to `try_with_fd_table`, so the fork child's call cannot satisfy it. |

## DEV-117 lane B follow-up, 2026-11-30

- Gus Kit imports its encoder through a private child of `file_io`. Its existing host fixtures load the file helpers directly to build inputs for the document tests.
- IPC resolves the writer pair into an opaque observation handle, so the syscall can preserve descriptor identity across dropping the process manager guard without acquiring the pipe buffer lock.
- The provisioning guard restricts published pool methods to atomics, slice operations, and reviewed local calls because TCP and VirtIO already call into the pool while holding locks.
- The builder reserves its bounded slot array on the first provisioning call because VirtIO adds the queue pairs and spare frames in stages. It converts to a boxed slice before leaking the slot storage so partial DMA provisioning releases unused capacity.
- SDK isolation recognizes literal Markdown paths in executable and build or test source files, including common joined paths. It uses path context for duplicate basenames so a reader of one README does not classify unrelated historical README files as build inputs.
- The GT 710 fixture searches for the array terminator from `PANEL_MODES` because an earlier array can use the same terminator.

The new packet provisioning, pipe observation and SDK isolation checks failed on the parent. The
scratch controls reintroduced shared packet provisioning and a raw lock, suppressed a queued
writer, planted an encoder reference in the save module's render function, dropped the native
extension modes, added SDK dependencies to build and generated inputs, and removed the direct
spawn constructor link. The respective checks rejected the controls. Local evidence is in
`target/dev116/mutation-*.log` and the scoped guarded run is under `target/dev116/final/`.

The remaining DEV-115 clusters stay in [the inventory](host-checks-inventory-20261130.md).
Kernel boot evidence comes from the workflow's pre-merge gate under DEV-101(3).

## DEV-119 lane B follow-up, 2026-11-30

- The packet guard bans provisioning through the end of the module and checks calls in each
  published pool implementation because the same module also contains separate packet types and
  a fallible buffer allocator.
- The SDK guard resolves explicit parent-relative paths against the reader's directory because
  a repository-root README and a crate README can share the same basename.
- The SDK guard falls back to suffix matching when resolution finds no tracked file because
  the BreenFS format test appends a `/../../` suffix to `CARGO_MANIFEST_DIR`.
- The GIC startup check uses the kernel's version-neutral serial marker in full POST and
  interrupt mode because both modes had the same stale GICv2 pattern.

## DEV-146(3) GT 710 host fixtures, 2026-12-01

- The core adapter fixture follows the PRI sampling API from `9267f979b` and the
  asynchronous presentation API from `c125f5bc0` because the producer still
  exercises the same completion and refusal controls without presenting or injecting PRI errors.
- The upload-order fixture follows `1e648f575` through setup and the registered
  finalizer because the suite entry points now leave those steps to the runner.
- The startup-bulk fixture uses the successful synthetic GPU transcript and
  exit status `0` because `a31101134` requires a passing production companion.

## DEV-147(3) teardown structure, 2026-12-01

- `2942f8a0e` made each host test thread leak its decoded-node budget, and
  `fc632d224` made each host mount leak its dirty pool. The existing companion
  `Box::leak` census rejected both sites on main.
- DEV-39(2) detail for decoded nodes. Each host budget is owned by its thread
  and the charges that debit it because a cache can outlive the inserting
  thread and must still return those bytes when it drops.
- DEV-39(2) detail for dirty mounts. Host mounts and queued tickets share
  ownership of the pool because each can still release a charge or queue slot
  after another owner drops, while kernel mounts use their static pool.
- `91f486cc1` (#3427) added the opaque `s.state` field assignment in
  `stall_exec_control`, breaking the V3 census and both of its console and
  scheduler-mutation controls. The console control prints the unexpected rows
  and the scheduler mutation must find exactly its injected row.
- DEV-39(2) detail for `STALL_EXEC`. `STATE` constructs a reply from the
  immutable request and the slot snapshot because reply construction exposes
  the only field being returned without an opaque state assignment. The host
  check verifies that releasing an unused arm returns the PID to `IDLE` and
  its next exec passes the hold point. A released hold keeps its `RELEASED`
  receipt after the waiter can proceed.

## DEV-151(5) GPU host fixtures, 2026-12-01

The eight host modules reproduced on clean main at `2d61f2299`.
The fixes follow the current production code through its original assertions.

- `gt710_ce_pause`. `6627ebd24` moved prepared wait release to `task::park`,
  and `547f6c9d3` moved CE pause's guard there. The harness compiles those
  helpers against its counted preemption model because both entry depths must
  still publish at depth one and return to their original depth.
- `gt710_icons_admission`. `f87aa4b48` moved the admitted-ID copy ahead of
  admission, and `fa79a8745` and `3375e9e74` made writer and fence allocation
  fallible. Extract through the start of setup and use the production fence
  reservation and rows because the replay still measures successful admissions
  and receipt handoffs. The wait bindings match `547f6c9d3` and `28fb2b4a2`.
- `gt710_readback_fence_wait`. `547f6c9d3` moved the native poll's preemption
  release to `task::park`, `28fb2b4a2` split the prepared wait by signal
  policy, and `f87aa4b48` replaced the replay send closure with a prepared
  request loop. The fixture runs the park release and reads the wait policy
  from that loop because receipt progress still uses the native polling path.
- `gt710_worker_fence_wait`. `c48b19b96` made warm-up deadlines depend on
  each context's `warm_required`, and `547f6c9d3` added the prepared-wait
  guard. The fixture supplies the field and models an already braked caller
  because its clock measures fence completion and presentation deadlines.
- `gt710_core_ownership`. `f0385e26f` added the mode table to native install,
  `ae9b3e5db` guarded recovery with a canvas hold, and `843fe1705` moved CE
  case reservation and proc formatting to fallible helpers. The fixture
  supplies the mode table and canvas boundary, compiles the production
  formatting, and ends the CE slice at case reservation because the outcome
  being checked is the ownership refusal before probe work.
- `gt710_allocation_failure`. `addb3858e` moved backlog reservation behind
  a helper, `fa79a8745` moved the count above the old slice, and
  `3375e9e74` added submission-row reservation. The slice includes the
  count, helper, and real row type because both large allocations must still
  return ENOMEM before any request enters the backlog.
- `gpu_window_context`. `e11473390` switched the cache to a reserved
  vector and added a conditional remove helper, and `e9fd5e742` inserted
  retirement setup at the top of `Target::make`. Extract the production
  cache and find its call within `make` because reuse, reset replacement
  and failed adoption exercise that cache.
- `gt710_window_lifetime`. `24b659f45` moved `mapped_bytes` from the
  process row to the address space, `3375e9e74` changed GPU and remnant
  reservations, and `7ab7ee218` made the native census fallible.
  `480a96d84` and `e9fd5e742` connected explicit buffer release to receipt
  waits. The fixture uses the production limits functions on a modeled
  address space because exec replaces the mapping while old device receipts
  still own its charges. The churn case holds additional buffer references
  through DESTROY and drops them afterwards because the current call waits
  for buffers whose last reference it owns, and the B12 drain needs actual
  delayed unrefs to exercise the existing timing and accounting checks.
