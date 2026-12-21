# Host tests

## Native execution and libbreenix

On macOS and FreeBSD, use `scripts/host-checks.py run --check rust-userland:PACKAGE`
for a userland member or `--check rust-crates:libs/libbreenix` for the library.
The guard checks Cargo's target-specific dependencies, including development
dependencies for tests. A linked test runs under Linux because libbreenix
selects raw syscall numbers by CPU. The terminal dependencies of `top`
also require Linux for host tests.

Before native execution outside the runner, use
`nice -n 15 python3 scripts/host_safety.py check --manifest-path userland/Cargo.toml -p PACKAGE`.
Proceed only on exit 0, with a binary built from the checked package and features.

Use a local Docker daemon and the bcapture Linux recipe, which lives in Breenix
Wonderland since the cut: `tools/bcapture/README.md` in the Wonderland tree that
`python3 scripts/wonderland-tree.py fetch` caches at the commit `userland/WONDERLAND` pins
(see [Wonderland-owned checks](#wonderland-owned-checks)).
Rebuild older images to include the SSH client, OpenSSL command, and Rust
compiler used by test fixtures. Set `BCAPTURE_LINUX_IMAGE` to the full image
ID to pin the run. Otherwise the guard resolves the local
`breenix-bcapture-linux` tag to an ID before each cross-build. Install the
matching musl standard library for the pinned nightly.

For example, from the checkout root on ARM64,

```sh
mkdir -p target
python3 scripts/wonderland-tree.py fetch
W=$(python3 scripts/wonderland-tree.py path)
nice -n 15 docker build --iidfile target/host-image.id -f "$W/tools/bcapture/linux.Dockerfile" "$W/tools/bcapture"
export BCAPTURE_LINUX_IMAGE=$(cat target/host-image.id)
export CARGO_BUILD_JOBS=8 RUST_TEST_THREADS=8 RAYON_NUM_THREADS=8
nice -n 15 python3 scripts/host-checks.py run --check rust-userland:fuser --jobs 1
```

The guard cross-builds with `cargo test --no-run` and `rust-lld`. Cargo then
launches test artifacts and doctests through a container runner with no
network, a read-only checkout, and private scratch space. A missing image,
a dependency lookup error, or a test failure fails the check.

## Wonderland-owned checks

`userland/` is Breenix Wonderland's tree at the commit `userland/WONDERLAND` pins.
Three of its checks read `tools/breplay` or `tools/bcapture`, which only Wonderland
has, so they run in a Wonderland worktree at that commit rather than in this
checkout. Wonderland's `scripts/check.py` does not run them.
`scripts/wonderland-tree.py` caches the worktree under
`BREENIX_WONDERLAND_CACHE` (by default `~/.cache/breenix/wonderland`), refuses a
cache inside the checkout, and refuses a tree that is missing or has changes:

```sh
python3 scripts/wonderland-tree.py fetch   # clones or fetches Wonderland at the pin
python3 scripts/wonderland-tree.py list
```

| Check | Covers | Runs |
|---|---|---|
| `battery-coverage` | `userland/battery/tests/batteries.rs` `coverage_table_is_current` | host check `wonderland:battery-coverage` |
| `disk-oracles` | `userland/disk_oracles.py` | `nice -n 15 python3 scripts/wonderland-tree.py run disk-oracles SCRATCH`, with Docker and `BCAPTURE_LINUX_IMAGE` set |
| `tzdata` | `userland/zic/check_tzdata.py` | `nice -n 15 python3 scripts/wonderland-tree.py run tzdata`, with Docker and the network |

`scripts/host-checks.py` skips `coverage_table_is_current` by its exact name in
`rust-userland:battery` and runs it as `wonderland:battery-coverage`, which fails
when the cached tree is missing or the test did not run. The two oracle scripts
are not host checks, because they need Docker and `tzdata` downloads IANA's
release; `run` builds the binaries and bcapture they read in the cached tree,
then runs them there.

## Prerequisites

Host checks need the pinned Rust toolchain with rust-src and llvm-tools-preview,
Swift, Python 3, NASM, clang/LLVM and e2fsprogs (`debugfs`, `mke2fs`, `e2fsck`).
See [SDK host prerequisites](sdk/reference.md#host-prerequisites-and-sdk-build)
for the compiler requirements. Export `CARGO_BUILD_JOBS=4`. From a fresh checkout,
materialize the pinned Rust library before preparing the real launcher executables:

```sh
export CARGO_BUILD_JOBS=4
scripts/rust-fork.sh sync
scripts/build-host-test-tools.sh
```

This builds the run inspector CLI, xtask, both retired x86 QEMU launchers and
the console SHA-512-crypt helper;
it does not boot a guest. The policy tests invoke the retired launchers only to
verify that they refuse execution, so it builds them as the root test build does
(debug, default features, in `target/debug`) and shares that build. The command
uses the pinned Rust toolchain, Swift and the repository's normal native build
prerequisites. `scripts/host-checks.py` runs it as `inputs:host-test-tools`, after
the root test build and before the checks that use these tools.

The toolchain port checks read inputs staged for the current commit. Stage them
in this order before a full `scripts/host-checks.py` run:

```sh
nice -n 15 python3 toolchain/tests/host-check.py stage-python-tests
~/.claude/tools/deploy-lock.sh run breenix-bench-sitting -- \
    scripts/bench-qemu-arm64.sh linux-host-check
```

The second command boots the bench rig's pinned ARM64 Linux guest for
`toolchain/tests/bcc/linux_dev.py` ([RIG.md](../userland/bbench/RIG.md#linux-host-check)).
Staging checks the reference Clang, `rust-interop.o` and the linker parity corpus
against the SHA-256 pins in `toolchain/rust-host/host-fixtures.json`. The input
store holds one file per input, named by its SHA-256; a directory input is one
archive. On a mismatch, staging names the re-pin command,
`nice -n 15 python3 toolchain/tests/host-check.py repin-host-fixture NAME`.

`tests/arm64_el2_handoff_test.py` runs a few instructions of `boot.S` as a
bare-metal image on QEMU TCG, so the runner puts it in the `qemu-images` group,
which a run includes only when `--group qemu-images` or `--check` names it.

The console staging tests locate the helper in `target/host-test-tools` after
that preparation command. `CONSOLE_HASH_HELPER` can select an existing executable.
Run Python discovery at normal CPU priority:

```sh
python3 -m unittest discover -s tests -p '*_test.py'
```

A missing executable is a failing prerequisite with the preparation command in
its diagnostic. `BREENIX_RUNS_BIN` can select an already built run inspector CLI;
`BREENIX_POLICY_BIN_DIR` and `BREENIX_POLICY_XTASK` select the policy launchers.

Do not wrap discovery in `taskpolicy -b`: the launcher priority checks require
normal policy, and background policy can exhaust subprocess deadlines.

The Rust host checks are the root integration tests, xtask, and the standalone
`tools/*-host-tests` crates. Build their test executables with `cargo test
--no-run` under `scripts/build-background.sh`, then run the executables at normal
priority. When invoking root test executables directly, export
`CARGO_MANIFEST_DIR="$PWD"`, which Cargo normally supplies at runtime.
The root command uses `--release --features testing,external_test_bins
--tests`; do not also run `scripts/run-structure-tests.sh`, since Cargo includes
those same suites. The console crate also has a behavioral input executable:
`cargo run --manifest-path tools/console-host-tests/Cargo.toml --bin input`.

The boot-memory checks cover the loader-to-kernel UEFI map handoff, page-table
construction, firmware RAM normalization, boot carves and the frame metadata
(`tests/frame_meta.rs`: its lookup, its sparse placement, and its lease rules
against the extracted pre-E1-3 ledger). The same crate holds the allocator's front
(`tests/kmem_front.rs`: contexts, the emergency reserve and the shrinker registry under a fixed
lock schedule), the OOM caller inventory scan (`tests/oom_inventory.rs`, which checks
`docs/plans/e1-oom-inventory.json`) and the kernel VA windows (`tests/kva_window.rs`: racing
table installs, flush before free against a TLB that follows SDM vol. 3A §4.10.4.1 on 4 CPUs,
the pending list, the free-extent trees and the windows' placement on E1-2x's PDPTs), and the span arenas,
vmap allocations, DMA bus-address check and layout routing (`tests/span_vmap.rs`: span lifecycle and
flush before free, the slow path's step-2 span drain, vmap growth in place and PTE moves with no copy,
`bus_address` refusals, and one layer per layout over E1-9's grid), the buddy allocator, zones and per-CPU
page caches (`tests/buddy_zones.rs`: invariants after a seeded workload, fragmentation and mobility grouping,
the `DMA32` reserves, watermarks, page-cache batches, classes and remote drains, the OOM path and block-lease
returns; `tests/buddy_runs.rs`: 2 MiB and exact runs after the frontier, and AHCI's placement under a 32-bit
limit), and the driver call guard (`tests/driver_dma.rs`: each driver takes device memory through `dma::alloc`).
Run them with
`cargo test --manifest-path tools/kmem-host-tests/Cargo.toml`. The block-cache shrinker's
test is in `block-host-tests`.

The page cache's pure modules (`docs/plans/e3-page-cache.md`, E3-1) are the radix
tree, the page-state table, the readahead window, the LRU scan, the dirty charge
and the OOM selection in `kernel/src/memory`. Run their checks with
`cargo test --manifest-path tools/pagecache-host-tests/Cargo.toml`.

Run the standalone `tests/*_host.py` programs separately: discovery's
`*_test.py` pattern does not include them. The SDK Python checks use
`python3 -m unittest discover -s sdk/tests -p '*_test.py'`. The run inspector's
Swift tests require the packaged app: run
`scripts/build-background.sh make -C tools/breenix-runs app-debug` before
`swift test --package-path tools/breenix-runs`. Its import hook check is `python3 tools/breenix-runs/scripts/test-import-hook.py`.
On macOS, run compilation subprocesses under `scripts/build-background.sh`
while keeping test executables and discovery at normal priority. The
production-cleanliness host checks build their own kernel images; the root host run does not require a prior guest boot.

## Opt-in Mac determinism checks

From a fresh checkout with the pinned port inputs available, run these commands
at the repository root. If the full staging command already succeeded at this
commit, run only the `port-check` command with the same exports.

```sh
export CARGO_BUILD_JOBS=4 RAYON_NUM_THREADS=8 RUST_TEST_THREADS=8
nice -n 15 python3 toolchain/tests/host-check.py stage-python-tests k6 k5-compilers k7-twins selfhost
nice -n 15 python3 toolchain/tests/host-check.py port-check scripts/rust-host/determinism.py k5-compilers k7-twins selfhost
```

The `selfhost` stage combines E6 tool inputs and K6 hosted inputs in
`selfhost-fixtures/<arch>`. The Mac receipts pin this combination. The raw K6
directories alone lack the tool sysroot libraries.

`port-check` loads the current commit's manifests. The runner compiles
`tests/determinism.rs` once and runs x86-64 and AArch64 in separate processes,
each with its staged K5 rustc and K7 Cargo. Each case compares seven outputs
between two builds and checks both builds against the architecture's receipt.
