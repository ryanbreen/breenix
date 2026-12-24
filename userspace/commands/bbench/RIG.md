# ARM64 QEMU rig

`rig.py` runs bbench on Breenix and on a stock Linux in the same ARM64 QEMU VM
shape on this Mac (DEV-31). Each run writes two schema-v1 series,
`<run>-linux` and `<run>-breenix`, with target `arm64-qemu`, to
`~/Library/Caches/breenix-devbox/bench-series/`. Each row's Breenix/Linux
ratio judges the kernel mechanism behind it.

## The shape

Both guests use the repository's standard ARM64 configuration (`run.sh` and the
production-profile boot test), at the memory the compile rows' suites declare:

- `qemu-system-aarch64 -M virt,gic-version=3` through `scripts/qemu-arm64.py`,
  with 4 vCPUs. On Apple Silicon the launcher picks HVF with `-cpu host`;
  `BREENIX_ARM64_QEMU_ACCEL=tcg` gives TCG with `-cpu max`. The rig asks the
  launcher (`--print-profile`) for each boot's profile, writes it into the
  series' hardware field and the sidecar, and refuses guests launched with
  different profiles (`test_rig.LaunchProfile`);
- 2048 MiB. The default boot has 512 MiB, but `docs/suites/*.json` declare a
  `minimumGuestMemory` of 1024 MiB for rustc and cargo and 2048 MiB for the
  toolchain effort's self-host acceptance. The rig takes the largest of the
  three, so neither system's page cache is held below that standard;
- one 8192 MiB raw root disk on `virtio-blk-device` with `format=raw,cache=writeback`
  (QEMU's default): BreenFS on Breenix, ext4 on Linux;
- `virtio-net-device` on user networking, with SSH forwarded from a loopback
  port;
- `virtio-rng-device` and the virtio GPU, keyboard and tablet devices.

The guests differ only in what they boot. Breenix boots its production kernel with
`-kernel`. Linux boots the distribution's own kernel through QEMU's edk2
firmware.

## Inputs

Breenix comes from this checkout at the commit being measured. Build it first,
from a committed tree, with the hosted toolchain's build caches named the way
the rustc and cargo suite boots name them:

```sh
toolchain=$HOME/.local/share/breenix/toolchain
BREENIX_RUSTC_PORT_BUILDS=$toolchain/k5-aarch64-pgo \
BREENIX_K7_STAGE=$toolchain/k7-aarch64/stage \
BREENIX_E6_TOOLCHAIN=$toolchain/e6/aarch64 \
    scripts/bench-qemu-arm64.sh build-breenix
```

`BREENIX_RUSTC_PORT_BUILDS` is the ARM K5 cache. Its `hosted/` supplies the
compiler and driver, and `shared-libc/libc.so` supplies the ABI
reference for the locally built `libc.so`. They must be the ones
`toolchain/rust-host/k5/aarch64.json` pins: since #3605 that record pins the
PGO build (its `hosted_release` entry, mode `pgo`), and `--rustc` staging
(`scripts/rust-host/rustc_port.py`) refuses a compiler or driver whose digest
differs. The cache's two link maps (`hosted/maps/`) are diagnostics a run does
not need (DEV-309(6)); see below.

`BREENIX_K7_STAGE` holds the ARM K7 Cargo, at `aarch64/bin/cargo`, whose digest
`toolchain/rust-host/k7/aarch64.json` pins. The tool target's E6 sysroot and link
inputs come from the capture `scripts/rust-host/e6_toolchain.py` makes with the
K5 Mac twin (`BREENIX_E6_TOOLCHAIN`, whose default lies under
`~/Library/Caches/breenix-e25`), pinned by `toolchain/rust-host/e6/aarch64.json`.
The twin is the Mac-hosted stage-1 rustc of the ARM K5 bootstrap, the
compiler whose digest `toolchain/rust-host/k5/aarch64.json` records as
`mac_rustc_sha256`. Rebuilding the E6 capture or the K7 Cargo runs it.

### Where the toolchain inputs live

Each of the four is a pinned build that takes hours to make again, so they live
under `~/.local/share/breenix/toolchain` and not in a cache directory.
Host cache housekeeping may delete idle children of
`~/Library/Caches/breenix-e25`, idle worktrees' `target/`, and run and
per-worktree images under `~/Library/Caches/breenix-bench`, so keep these
inputs out of those places.

| Input | Directory under `$toolchain` | Pin | If it is missing |
| --- | --- | --- | --- |
| K5 PGO compiler | `k5-aarch64-pgo/` (`hosted/bin/rustc`, `hosted/lib/<driver>`, `shared-libc/libc.so`; optional diagnostic `hosted/maps/*.map`) | `toolchain/rust-host/k5/aarch64.json` (`hosted_rustc_sha256`, `hosted_driver_sha256`, `hosted_link`) | Build it with the PGO recipe in `docs/plans/toolchain-pgo-20261207.md` ("Build recipe and time": `scripts/rust-host/build_release_llvm.py pgo --profile <merged profile>` with its K4 source, C++ header, LLVM and LLD inputs, then `x.py build --stage 2 compiler/rustc` with `--rust-profile-use`, keeping K5's hosted linker `scripts/rust-host/kd_link.py` and its `BREENIX_X2_*` inputs). That linker writes the two link maps, `rustc.map` and `librustc_driver-<hash>.so.map`, to `$BREENIX_X2_STAGE/maps/` as it links the compiler and driver. Copy the hosted compiler, the driver and the pinned `libc.so` into this layout (and, optionally, those two maps into `hosted/maps/`; see below), and check it with `python3 scripts/rust-host/rustc_port.py --arch aarch64 --cache $toolchain/k5-aarch64-pgo --stage-hosted <empty directory>` |
| K7 Cargo | `k7-aarch64/stage/` (`aarch64/bin/cargo`) | `toolchain/rust-host/k7/aarch64.json` (`cargo_sha256`) | Build it as `toolchain/rust-host/k7/README.md` describes (`x.py build --stage 1 src/tools/cargo` from an APFS clone of `$toolchain/k5-aarch64-twin/build`), install the ARM result as `aarch64/bin/cargo`, and compare `shasum -a 256` with `cargo_sha256` |
| K5 Mac twin | `k5-aarch64-twin/`, the twin bootstrap's run directory: `bootstrap.toml`, the `o5-before` and `o5-after` status files, the `bootstrap-final.json` receipt and `bootstrap-final.log`, and the build directory `build/`, whose `aarch64-apple-darwin/stage1/` holds the twin (`bin/rustc`, with LLVM linked statically) | `toolchain/rust-host/k5/aarch64.json` (`mac_rustc_sha256`) | Run the ARM bootstrap in `toolchain/rust-host/k5/README.md` ("AArch64 bootstrap and X2") with `$toolchain/k5-aarch64-twin` as its run directory in place of the cache it names, and `build.build-dir` set to its `build/`: hosts `aarch64-apple-darwin` and `aarch64-breenix-hosted`, targets `aarch64-breenix` and `aarch64-breenix-hosted`, at most four jobs, `x.py build --stage 1 compiler/rustc library/std`. Compare `shasum -a 256 $toolchain/k5-aarch64-twin/build/aarch64-apple-darwin/stage1/bin/rustc` with `mac_rustc_sha256`. Do not run `rustc_port.py --fork` to check it: that rewrites `k5/aarch64.json` without the PGO entries |
| E6 tool target | `e6/aarch64/` | `toolchain/rust-host/e6/aarch64.json` (`files_sha256`) | `python3 scripts/rust-host/e6_toolchain.py capture --arch aarch64 --twin $toolchain/k5-aarch64-twin/build/aarch64-apple-darwin/stage1/bin/rustc --out $toolchain/e6/aarch64` |

A rebuild whose digests differ from its pin is a different toolchain: re-pin it
and take a new headline, rather than mix it with rows measured on this one.

The two K5 link maps are diagnostics a run does not need (DEV-309(6)). The
compiler and driver are digest-checked against the pin either way, and the
guest image does not carry the maps (`scripts/rust_host_stage.py` stages the
compiler and driver). `build.sh --arch aarch64 --rustc` stages a K5 directory
without them, prints which maps the cache lacks, and goes on. A lane report
need not mention them, and they are no reason for the 5.5-hour PGO rebuild. A map
that is present must still match its pin. They come only from the PGO link
that built the pinned driver: `kd_link.py` writes them beside that link,
under `$BREENIX_X2_STAGE`, and the copy above is the step that puts them in
`$toolchain`; copy them before that stage directory is cleaned if you want
them for symbolizing. A tree
older than #3605 pins the control build: build its K5 and K7 with the same
recipes (the LLVM builder's `control` mode for the control build).

`build-breenix` runs the builds the
`rustc,cargo` suite boot runs (`scripts/boot-interactive.sh`):

```sh
userspace/programs/build.sh --arch aarch64
userspace/programs/build.sh --arch aarch64 --bbench
userspace/programs/build.sh --arch aarch64 --rust-link
userspace/programs/build.sh --arch aarch64 --hosted-bin suite-rustc --features rustc
userspace/programs/build.sh --arch aarch64 --cargo-suite
userspace/programs/build.sh --arch aarch64 --rustc
userspace/programs/build.sh --arch aarch64 --kd-libc
userspace/programs/build.sh --arch aarch64 --kd-loader
scripts/create_ext2_disk.sh --arch aarch64
cargo build --release --target aarch64-breenix-kernel.json -Z build-std=core,alloc \
    -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64
```

It then copies `target/ext2-aarch64.img`, stages the hosted toolchain into that
copy with `scripts/rust_host_stage.py --suite rustc,cargo` (the suites' own
staging, which checks the K5 and K7 binaries against their build records and the
new shared libc against the pinned K5 exports), extends it
to 8192 MiB, and converts it to a BreenFS root with `scripts/create-breenfs-root.sh`
(the converter `scripts/lib/root-fs.sh` runs for `--root-fs breenfs`; it uses
Docker on macOS). The result is
`~/Library/Caches/breenix-bench/breenix-arm64/<worktree-hash>/root.raw`,
where the directory name is the SHA-256 of the resolved absolute worktree path.
The build holds that directory's lock from the first build command through
publication of `build.json`, which records the commit and the SHA-256 of the
kernel, the BreenFS image and the four bbench binaries. The macOS converter's
Docker build volume uses the same worktree hash. Run `build-breenix` once per
worktree to populate this cache.

Before reserving the run ID, `run` checks the stamp against HEAD and checks the
test SSH key and image size so a refused run can reuse the ID after a build.
Before either guest boots, `run` repeats those checks under the worktree lock,
clones each artifact and checks the clones against the stamp.
The verified image copy becomes `runs/<run>/breenix-disk.raw`, so no
second image copy is needed in `inputs/`. The run releases the lock after the
snapshot. Both the initial boot and any restart use those private inputs, and the
sidecar records the verified stamp (`test_rig.BuildIdentity`).
Linux builds bbench from the same commit (`git archive` of the stamped commit).

Both systems build bbench with one recipe (DEV-311(4b)): the `bbench`,
`bbench-oz` and `bbench-o3` profiles, which `userspace/commands/Cargo.toml` (where the
Linux guest builds) and `userspace/programs/Cargo.toml` (Breenix's build) define
as the same tables, naming each setting: opt-level z with libbreenix at 3, thin
LTO, panic abort, 16 codegen units, no debug information, and overflow checks and
debug assertions off (`test_rig.CryptoOptLevels`). `bbench-oz` keeps libbreenix
(the crypto) at opt-level z and `bbench-o3` builds everything at 3. Each side
still links its own standard library and libc: Breenix builds its std from the
fork with the profile and links libbreenix-libc statically; Linux links the
distribution's prebuilt std and glibc. `build_exit.py` emits `bbench-exit`,
the fork-exec child, as a freestanding ELF with one executable segment and a
direct exit syscall. The rig installs the same stamped ELF on both guests,
checks both copies against its digest, and copies the Linux binaries back into
the run directory (`linux-probes/`). The sidecar's `probes` records the
SHA-256, size, ELF type and program interpreter for each guest's four binaries.

The shared `breenix-arm64/test-ssh/` directory keeps the image's test-only SSH
key, which the rig creates once under its own lock. The rig logs in as
`sshtest`. `--bbench` builds `bbench` and `bbench-exit` with profile `bbench`,
and `bbench` again with `bbench-oz` and `bbench-o3`, into
`userspace/programs/target/aarch64-breenix/<profile>/`. The rig uploads those
four binaries over SSH.

`linux-arm64.json` pins Linux: the Ubuntu 24.04 LTS arm64 cloud image from a
dated release directory and its SHA-256 from that release's `SHA256SUMS`.
`fetch-linux` downloads it into `~/Library/Caches/breenix-bench/linux-arm64/`
and refuses any copy whose digest differs, whether downloaded or cached. It then
converts the image to raw at the rig's disk size. `provision-linux` boots
the image once with a cloud-init seed. It creates the `bench` account, installs
`gcc`, and installs rustup's `nightly-2025-06-24`, the upstream commit
706f244db that the Breenix Rust fork (a763a7dd7) builds on. It then turns
off the apt timers and cloud-init. The rig leaves the kernel as shipped: Linux is a
black box that we boot, run and time.

### Linux host check

The host check `toolchain/tests/bcc/linux_dev.py` needs a native Linux executor.
On the Mac, it reads the receipt that this rig command writes for the current
commit into `target/host-checks/toolchain-port/linux-dev.json`:

```sh
~/.claude/tools/deploy-lock.sh run breenix-bench-sitting -- \
    scripts/bench-qemu-arm64.sh linux-host-check
```

Run it in the checkout whose host checks it serves, after the commit and
after `fetch-linux` and `provision-linux`. The command boots a copy of the
provisioned pinned guest, runs the bcc Linux corpus there from a `git archive` of
the commit, and records the guest's output with the commit and image digest. A
receipt for another commit, image or a partial corpus fails the host check.

## Running

```sh
scripts/bench-qemu-arm64.sh run --run qemu-20261127-main
```

To measure detached `origin/main` with the rig from a separate branch, run
`build-breenix` in the detached tree first. Then run both guests and record their
series together with Vigil:

```sh
~/.claude/tools/deploy-lock.sh run breenix-bench-sitting -- \
    scripts/bench-qemu-sitting.sh rig-toolchain-20261201 /path/to/detached-main
```

The sitting uses the detached tree's stamped image, bbench binaries and source
commit. Before starting each guest, the rig waits for the one-minute load
average from `sysctl -n vm.loadavg` to be at or below half the host CPU count,
using the threshold from the rig checkout's [host-slots.py](../../../scripts/host-slots.py).
It also waits for `pgrep -x restic` to find no process and for the time in New
York to be outside 02:00–02:20. If `BREENIX_BENCH_OVERNIGHT_MARKER` is set to
a path, the rig waits for that file between 23:00 and 06:00 ET. Hold the
`breenix-bench-sitting` deploy lock for the whole sitting, including guest boots.

The launcher takes the Mac's boot slot and the host-wide ARM64 QEMU lock. It
waits for a quiet host, then runs `rig.py`. The rig boots both guests and keeps
both up. For each case it takes sample 1 on Linux, then on Breenix, then sample
2 on each, and so on, so host drift lands on both systems. `--count` sets the
samples per case (default 5), `--cases` selects a subset, and `--headed` shows
the VMs in windows. Receipts, serial logs and QEMU command lines go to
`~/Library/Caches/breenix-bench/runs/<run>/`. The rig stops only the QEMU
processes it started, by the pid it recorded.

After both guests stop and both series are written, the rig removes
`breenix-disk.raw` and `linux-disk.raw`. Receipts, serials, QEMU argv, logs and
series stay available. To remove those same disks from existing runs whose
directories were last modified more than one hour ago and whose two series
files are present, run:

```sh
scripts/bench-qemu-arm64.sh prune
```

The command reports the number of disks and filesystem blocks removed from the
run directories. APFS clones can share blocks, so that count can exceed the
increase in volume free space.

The run ID must make two series IDs Vigil accepts (`<run>-linux` and
`<run>-breenix`, each at most 120 characters), a note reference to each sidecar
with no host name, and a valid session field. The rig checks those three before it
reads inputs or boots a guest (`test_rig.RunIds`).

A guest that stops or stops answering SSH is booted again, at most twice. A
restart that fails setup (the root check, an upload or the fixture) stops that
guest, and its remaining samples are recorded as lost
(`test_rig.RestartThatFailsSetup`). The Cargo no-op row times a build only after
its warm-up build succeeded. After a failed warm-up, each sample records the
warm-up error and runs no build (`test_rig.CargoNoopWarmup`).

## Paired rounds under load

```sh
~/.claude/tools/deploy-lock.sh run breenix-bench-sitting -- \
    scripts/bench-qemu-arm64.sh run --run paired-micro \
    --paired --count 9 --round-size 8 --cases malloc-4t,fork-exec,file-map,fsync,malloc-1t,getpid
series=~/Library/Caches/breenix-devbox/bench-series/paired-micro
scripts/bench-qemu-arm64.sh ratios "$series-linux.series.json" "$series-breenix.series.json"
```

`--count` is the number of Linux/Breenix round pairs in paired mode (default
five). Each guest takes up to `--round-size` samples of each selected case
before handing off to the other guest. Linux leads odd pairs and Breenix
leads even pairs. The single `bcc` sample stays in the first pair by default.
Use `--bcc-each-pair` to take one `bcc` sample per guest in every pair.
The rig saves globally numbered
receipts so the matching sample ordinals and round boundaries can be recovered.
It aborts a paired sitting if a guest needs a restart, leaving the receipts
and logs for diagnosis.

DEV-263 measured 9.64 s for Linux to answer SSH and 10.46 s for its setup.
Breenix took 2.05 s and 0.65 s respectively. QMP pauses and resumes the two
guests across rounds so each boot and setup happens once. The other guest's
vCPUs stay paused while samples run. Eight samples per case is the default
round size. Every round covers all selected cases, so the gap between matched
samples grows with both the round size and the number and duration of the cases.
The paired log records a host monotonic dispatch timestamp for each sample.
Two DEV-264 sittings of the seven acceptance rows at 21 pairs of 12 samples
had median matched dispatch gaps of 5.71 s and 5.55 s when Linux led and
5.57 s and 5.46 s when Breenix led. Individual dispatch gaps ranged from
3.37 s to 7.42 s. Use smaller rounds or fewer cases when a shorter gap matters,
and compare timestamps for the same case and sample ordinal.

### Resume warm-up

After each QMP resume, a guest runs `--warmup` untimed samples (default 3) of
each row before that row's timed samples in the round, the same count on both
guests and in each pair (`test_rig.ResumeWarmup`). Their receipts go to `<system>/warmup/` in the run
directory, which no series or paired ratio reads. When a warm-up fails, the
guest runs no further warm-ups of that row in the round, and each of the row's
timed samples in the round records the warm-up error in place of a run, so
`paired_rows` drops those ordinals on both guests rather than pairing samples
with different warm-up histories. The self-host builds, the
Cargo no-op row (whose seed build is already its warm-up) and the host-driven
network case take no warm-up samples. The sidecars record the count
(`resumeWarmup` on both, `paired.warmupSamples` on Breenix's), and the series
note gives it after the paired note.

The count comes from where each sample sits in its round
(`python3 userspace/commands/bbench/resume_warmup.py RUN ...`): each successful sample
over its round's median for the case's row, by position from the case's first
sample in the round. A guest that goes second in a pair was paused through the
other guest's round; one that leads ran the round before it (except in pair 1,
where both resume from the pause that follows setup). Over 21 paired
sittings of 9 December before this change (fork-exec, file-map, fsync and
sequential among their first rows), the medians were:

| Rounds | Row, first in its round | Position 1 | 2 | 3 | 4 |
| --- | --- | ---: | ---: | ---: | ---: |
| Breenix second (14) | `process.fork-exec` | 1.62 | 1.26 | 1.01 | 1.03 |
| Breenix in pair 1 (8) | `process.fork-exec` | 1.54 | 1.26 | 1.12 | 0.97 |
| Breenix second (6) | `memory.driver-map-touch` | 1.33 | 1.19 | 1.32 | 1.12 |
| Breenix in pair 1 (7) | `disk.sequential-write` | 1.15 (max 2.15) | 1.02 (max 1.88) | 1.02 (max 1.77) | 0.99 |
| Linux second (20) | `process.fork-exec` | 1.05 (max 1.71) | 1.00 (max 1.44) | 1.02 | 1.00 |
| Linux in pair 1 (7) | `disk.sequential-write` | 1.23 | 0.99 | 1.02 (max 2.02) | 1.01 |
| Either guest leading, each first row | | 0.94 to 1.04 | 0.97 to 1.02 | 0.98 to 1.00 | 0.99 to 1.02 |

A row that is not first in its round sits close to its median after position
1 on a guest that already ran a row since the resume: memory.anonymous-touch-descending
runs 1.01 to 1.09 at position 1 and 1.00 to 1.03 at position 2 in pairs after
the first, and getpid 1.00 to 1.01. Pair 1 is slower for longer (Breenix's
anonymous-touch-descending 1.53 and 1.09 at positions 1 and 2, Linux's 1.09, 1.08
and 1.06 at 1 to 3). Three warm-up samples cover the first three positions,
where the fork-exec rows sit above their round medians.
`memory.driver-map-touch` stays above 1.1 one position longer in 6 rounds; the
rig keeps a single count rather than fit one to each row (`RESUME_WARMUP` in `rig.py`).

An all-rows paired headline uses a round size of at least 5, so a round's
samples cover lead-order noise (DEV-273(3)). Round size 1 is for quick checks
only: with one sample per round, lead order shows in the pair ratios.

For each row and pair, both medians use the same successful sample ordinals.
If either guest lacks a row's metric, the rig skips that ordinal on both and
reports it. A sitting with mixed probe versions is refused. Historical receipts
without a version field are version 1.
The round ratio is Breenix divided by Linux for times and Linux divided by
Breenix for throughput. The table gives the median, minimum, maximum and count
of these ratios. A round with no matched successes contributes no ratio.
The median gives equal weight to the measured rounds.

Both schema-v1 series retain each guest's pooled sample statistics. The Breenix
series puts the paired median and matched Linux series ID at the start of each
measured row's `reason` because the existing Vigil schema preserves that field.
`breenix-pair-geomean.py` uses this annotation for paired headlines. Vigil
retains it on import and JSON export. Vigil's built-in charts still calculate
ratios from the pooled timing fields.

Keep the Breenix `.provenance.json` beside a paired series for the rig's
`ratios` command. The sidecar's `provenance.paired.rows` records the summaries
and individual round ratios. Paired runs lead with the sampling note so it
survives the schema-v1 note length limit and `ratios` can detect a missing sidecar.

## Profiling a row

```sh
scripts/bench-qemu-arm64.sh profile --run prof-20261130 --cases small-files,getpid \
    [--out DIR] [--baseline SERIES --linux LINUX_SERIES]
```

Profile mode attributes where a row's time goes on Breenix (ruling DEV-121(3a)).
It needs `build-breenix` at HEAD, builds the kernel with the `profile` feature
(`kernel/src/profile.rs`) into `target/profile` before taking the host's QEMU
slot, and boots only the Breenix guest, on that kernel, with the stamped image
and bbench binaries. It uploads `bprof` (`userspace/programs/src/bprof.rs`) and
runs each case once as `bprof run DUMP -- bbench ...`: bprof starts the
instrument, runs bbench, stops it and writes the dump. The Cargo no-op warm-up
runs unprofiled.

For each row of each case, `DIR/<row id>/` (by default
`~/Library/Caches/breenix-bench/profiles/<run>/`) gets the dump (`profile.bin`),
bbench's receipt, and `report.md`/`report.json` from
`scripts/profile/bprof_report.py`, symbolized against the profiled kernel and
the userland ELFs of the same build (the programs, the loader and libc, and the
hosted rustc and Cargo named by `BREENIX_RUSTC_PORT_BUILDS` and
`BREENIX_K7_STAGE`). The binaries the rig uploads under other names (bbench-oz,
bbench-o3 and the others under `bbench/bin`) are found by their guest path;
any other image is found by file name, and a name two different ELFs share is
left unresolved. The kernel names only the files opened or exec'd while a
capture is started, so for an image the dump leaves unnamed (a worker exec'd
before the capture) the rig asks the guest's `bprof paths` to find its path by
mount and inode, and keeps the answers as `guest-names.json`. An EL0 sample
taken while a munmap, mprotect, fixed mmap or execve was changing the mapping at
its PC is listed as `[pid N, mapping changing]` instead of being charged to
either mapping. The run keeps the ELFs it uploaded under other names in
`DIR/elves` (`DIR/elves.json` maps each guest path to its copy), and each
`report.json` records the SHA-256 of each ELF it symbolized against, so
`--summary-only --reanalyse` re-reads those copies and stops when an ELF it
would use has changed since the run. Rows that share a case share its profile. With
`--baseline`, `DIR/SUMMARY.md` collects the reports and sets each row's
profiled value beside that series' unprofiled median, which shows the
instrument's overhead. Profile runs write no series; they are single samples on
an instrumented kernel.

The instrument samples each CPU's PC at 4 kHz and accounts syscalls (count and
time from entry to exit), page faults by kind, idle time, IRQ handler time and
virtio-blk requests. Its report explains how the CPU time split is made; the
one bias to keep in mind is that code running with IRQs masked cannot be
sampled where it runs. When a CPU's sample ring fills (65,536 samples, 16 s of
one busy CPU), the split is marked partial and the dropped share of that CPU's
busy time is left unattributed.

The futex caller table counts syscall entries by operation and ELF symbol from
the saved EL0 PC. The two libc syscall wrappers use the saved link register to
resolve their caller when possible. A contended wait reached the wait queue,
and a contended wake woke at least one waiter. Futex entries have their own
131,072-record capacity and drop count, independent of the PC sample rings.

Access (ruling DEV-126, review of #3397): on a `profile` kernel, syscall 520
checks no credentials, so any process can start a capture and read system-wide
samples, image paths and kernel PCs. The rig drives it as `sshtest` (uid 2000,
in no privileged group). The ruling keeps that open control to the profile
kernel: syscall 520 exists only with the `profile` feature, no production,
release, R240 or suite image is built with it, and the profile kernel boots
only as the rig's single-account guest on the operator's Mac. If `profile` is
ever enabled in an image with more than one account, or one that leaves the
laptop, the access model is decided again first.

## Rows

The rig runs bbench's default set in each guest.

Compile rows run on both systems, each with its own toolchain for its own
native target. Linux uses the pinned `nightly-2025-06-24`. Breenix uses the
hosted build of the fork at `/usr/libexec/breenix/rustc`, with the
`aarch64-breenix` target and the settings of the cargo suite's invocation
(`RUSTC`, the sysroot, `bld`, `libc.a` and `linker.ld`). Both build with
`CARGO_BUILD_JOBS=4`. The Breenix series' toolchain field and note record that it
runs the fork, 16 commits ahead of Linux's nightly.

The `bobj`, `bld`, `bmake` and `bcc` rows use the R240 recipe. Each timed
command builds one package in the `toolchain` workspace with Cargo's `selfhost`
profile, offline and frozen, in a fresh target directory. The source archive
comes from the same stamped commit for both guests. Each guest uses its native
toolchain and target. The filesystem cache is left in its natural state. By
default there are five samples per package and one for `bcc`, as on the R240.
The ARM64 QEMU geomean's row set grows from 31 to 35 starting with the first
series that measures these rows.

The disk rows (sequential, small-files, walk and fsync) run on the filesystem
each system targets, which is each guest's root: BreenFS on Breenix (as on the
R240, where `/` and `/home` are BreenFS) and the distribution's ext4 on Linux.
A second disk is not used because BreenFS does not take Breenix's boot-time
`/home` slot (`kernel/src/fs/breenfs/boot.rs`), and the boot intent's explicit
mounts allow only read-only non-BreenFS volumes (`prepare_mounts` in
`kernel/src/fs/vfs/boot.rs`), which would leave an ext2 root read-only beside a
BreenFS volume.

Setup refuses the run unless the guest's `/proc/mounts` shows `/` as `breenfs` or
`ext4`, read-write. Each disk row's `cache` field names its filesystem. The
other rows, the compile rows included, run on that root too. The driver-map
rows map a 64 MiB file that bbench writes in each guest on the root disk, so both
systems map the same number of bytes. The SCP rows move 8 MB.

The audit's attribution rows (step 0.5) run on both systems:

- getpid ×1M, each call the `svc #0` instruction itself (`bbench::bench::getpid_syscall`),
  so no libc wrapper stands between the loop and either kernel;
- 64-byte malloc/free ×1M on 1 and 4 threads;
- raw TCP of 32 MB in each direction between guest and host;
- AES-256-GCM and HMAC-SHA256 from libbreenix's crypto, built at opt-level z
  and at opt-level 3. libbreenix picks its ARMv8 AES and PMULL backend at run
  time on Breenix and Linux alike (AT_HWCAP on Breenix, std's feature detection
  elsewhere), and each AES receipt's `cpu_aes_pmull` metric says which one ran.

Rows added by DEV-311(4):

- `memory.anonymous-touch` touches 256 MiB of fresh anonymous memory a page at a
  time from the bottom up, the order fault-ahead policies batch: it measures the
  fault-batching policy. `memory.anonymous-touch-descending` touches the same pages
  from the top down, so no fault lands just past the last one and each page takes its
  own fault: it measures the cost of a fault. The sidecar's `receiptCounters` gives
  each case's page faults: Linux's `/proc/vmstat` pgfault and the probe's own minflt,
  Breenix's `/proc/stat` `mapping_faults`.
- `disk.small-files-sync` times create, stat and unlink of 10,000 files through
  the return from `sync(2)` in one wall timer, with phase marks for attribution.
  The directories are synced before the timer starts. `disk.walk` and
  `disk.walk-teardown` share a raw `getdents64` walker. Teardown unlinks files
  and removes directories with `unlinkat` in postorder, then syncs. Both
  quiescence rows use `sync(2)` because Breenix has no syncfs; each guest has one
  writable storage filesystem, its root, and BreenFS's sync waits until the
  generation it asked for is durable and installed.

  **The walk times the walk (version 6).** The walk does not cause its
  fixture's 10,000 creates, so `disk.walk` times the `getdents64` walk and the
  work the walk itself causes, not work left over from building the tree. The
  fixture ends with two `sync(2)` calls, untimed, on both guests. One is not
  enough on Breenix. The sync's receipt wakes when the generation holding the
  creates is installed (`finish_publication` in
  `kernel/src/fs/breenfs/vfs.rs`). When the next generation recorded changes
  while that one was frozen, the commit worker then replays them onto the
  installed view and swaps that view in (`replay_off_lock`, design 6.1). Until
  the swap, the open view is a scratch fork that lacks the frozen creates. The
  walk ran beside that landing, and a teardown that started before the swap
  applied the 10,000 creates itself. In the 24 paired samples of rig check 14's
  sitting b, the walk took 3.1-3.8 ms in 17 and the teardown took 95.7-101.1 ms
  in the other 7. The second sync asks for the next generation, and the
  worker's freeze loop finishes a pending replay before it freezes that
  generation (`commit_generation`), so the walk starts with the fixture landed.
  On Linux the second sync starts after the first has written the fixture. The teardown keeps one
  sync at its end, so the work the teardown causes is still timed through its
  durability. Version 5 and earlier walk results ran the walk after one sync.
- `process.fork-exec` runs 100 children with raw clone (fork semantics),
  execve and wait4 on both guests, and its timer runs to the end of the
  children's reclamation on both. Linux reaps the exited child at
  [wait4](https://man7.org/linux/man-pages/man2/waitpid.2.html), so its
  sample ends at the last wait4 (then the boundary `/proc/stat` read and a
  failed open of `/proc/breenix/reclaim`, which Linux lacks). On ARM64 Breenix, an exit or exec retires the space it
  gives up on its own CPU, and an exit does so before the row is a zombie its
  parent can reap (`retire_own_space`); a space it cannot retire there goes to
  the deferred-reclaim queue as a receipt. Each push onto that queue (`push_pending_or_abandon`), a drain's
  requeue and an unpark included, raises `reclaim_queued` in `/proc/stat` under
  the queue's lock, so one deferred receipt can raise it several times.
  `reclaim_first_queued` counts first pushes only, and the `exit_retire` and
  `exec_retire` lines give each exit-time retirement's outcome by cause (the
  field order is in `RETIRE_OUTCOMES`, kernel/src/task/process_task.rs). The probe reads `/proc/stat` before the timer starts and
  again right after the last wait4 (`census_read_ns`). If the count did not
  move, no child's space reached the queue, each was retired before its parent
  reaped it, and the sample ends at the last wait4, before that read. If it
  moved (`reclaim_deferred` 1, `reclaim_queued` the difference), the timer runs
  on through the read until no retirement receipt is outstanding. A cumulative count is needed because a receipt the
  drain retires between the last wait4 and a census read would leave
  `outstanding=0` at the read with its reclamation after the timer's end.

  **The timed wait ends at the last settle (version 4).** The kernel keeps the
  receipts not yet settled as one count, changed beside each row's own count
  (`note_receipt_created`, `settle_retirement_receipt`, and a row dropped while
  still counting), so it equals the `reclaim outstanding` sum that
  `/proc/breenix/frames` takes under the process lock. A settle follows the
  drain's freeing of that receipt's frames and stores with Release, so a read
  of 0 means the frames are free. `/proc/breenix/reclaim` prints the count
  from one atomic load. The probe reads it in a loop with no sleep and yields
  between reads (`await_reclamation`), so a drain queued on the probe's CPU
  runs there, and the yield returns at once when no thread is queued. The window
  therefore ends within one read and yield of the settle that emptied the
  queue. Version 3 read the frame census and slept 1 ms between reads. In the
  42 deferred samples of the warm-up sitting (`wu-head-411fb305f`) a census
  read took a median 514 µs and the median wait was one read, so most of that
  `reclaim` phase timed the observer's own scan, and a sample that needed a
  second read added a 1 ms sleep and another scan: costs only Breenix paid.
  In the 43 deferred samples of version 4's first sitting (`wf-head-4fb1e6f8b`)
  a read of `/proc/breenix/reclaim` took a median 3.0 µs, and the timed wait a
  median 4 µs (3 µs to 3.6 ms; the long waits are receipts still behind their
  retirement fence, read up to 2,189 times).
  The reads and yields stay inside the timer, since they are how the wait
  observes Breenix's work (`reclaim_polls`, `reclaim_read_ns`).

  **A waiting sample's clock has no gap (version 5).** Versions 3 and 4 left
  the boundary `/proc/stat` read out of the headline, so reclamation that a
  drain on another CPU finished during that read went untimed. In
  sample 2 of `wf-head-4fb1e6f8b` the headline was 9,674,542 ns against a
  9,690,625 ns continuous interval, the 16,083 ns read missing
  (`process_work::tests`). From version 5 a sample that waits on reclamation
  times the read too (`headline_ns`), and `census_read_ns` still reports its
  cost; a sample that ends at the last wait4 ends before it. Linux has no
  queued count, which `reclamation_deferred` reads as a wait, so its samples
  include the read as well, then
  one failed open in a `/proc/breenix` it lacks. x86-64 Breenix retires an
  exiting process's space in place when no other thread ever shared it
  (DEV-338(2)c), and queues one that a `CLONE_VM` thread shared, or one it
  cannot retire in place, so only those samples keep the timed wait. Both guests settle
  untimed before the sample, so earlier work stays out of it.
- Phase marks retain `/proc/stat` in the receipt's `phases`. Adjacent phases
  of small-files and fork-exec share a boundary snapshot, and the wall clock
  includes time spent taking intermediate snapshots. The sidecar's
  `receiptCounters` reports busy and total CPU summed across the four vCPUs
  for each phase, in milliseconds.
- Each receipt also keeps `/proc/diskstats` and `/proc/vmstat` before and after
  (Linux has them; Breenix does not), and the sidecar gives the root disk's reads,
  writes, sectors and flushes per case.

The Linux sidecar's `facts` record what its kernel does that Breenix's does not:
`uname -r`, the command line, each `/sys/devices/system/cpu/vulnerabilities`
entry, the transparent huge page setting, and the kernel config's digest and its
hardening and preemption options.

## Tables

The tables follow DEV-311(3). `tables.TABLE_OF` assigns each current row.

| Table | Rows | In the headline |
| --- | --- | --- |
| OS | process: getpid, fork-exec; memory: anonymous-touch, anonymous-touch-descending, driver-map-touch; disk: sequential-write, sequential-read, small-files-sync, walk, walk-teardown, fsync; network: tcp-guest-to-host, tcp-host-to-guest | Yes: its geomean is the headline |
| OS work with unmatched user code (historical) | process.fork-exec, disk.walk from version 1 | No |
| User-space compute | ssh.aes256-gcm-oz, -o3, ssh.hmac-sha256-oz, -o3; memory.copy-bytes, memory.malloc-1t, memory.malloc-4t | No |
| Toolchain | the nine compile rows, process.rustc-first-output | No |
| SSH stack | ssh.round-trip, network.scp-upload, network.scp-download | No |
| Phases | disk.create, disk.stat, disk.unlink, memory.driver-mmap, memory.driver-touch | No |

The rule: a row is in the OS table when both systems run the same user code, only
the kernel differs, and its timer runs to the end of the work the row causes. One
row per distinct measurement: a row whose timed window lies inside another OS row's
window is reported among the phases, not counted again (driver-mmap and driver-touch
lie inside driver-map-touch; create, stat and unlink inside small-files-sync, and
they end before the work they cause). Rows that compare toolchains (each system's
own compiler, std and linker), user-space code (the crypto, and the libc's malloc
and memcpy that copy-bytes and the malloc rows time: glibc's on Linux,
libbreenix-libc's on Breenix), or the SSH servers (OpenSSH with PAM against sshd)
report in their own tables. `memory.copy` (retired) and
`network.bsync-upload` (R240 only) report in no table. driver-map-touch times
`mmap`, the touches and the `munmap` that releases the mapping (`unmap_ns`).

The series sidecar records `probeVersion`. Version 2 moves fork-exec and walk
into the OS table. Older fork-exec and walk results keep their historical table,
and the older walk-teardown results used each guest's own iterator. Version 1
small-files-sync results used the sum of the four phase timers. Version 3
takes fork-exec's boundary `/proc/stat` read out of the timer on both guests
and ends a Breenix sample at the last wait4 when `reclaim_queued` did not move;
version 2 timed that read and waited on `/proc/breenix/frames` in each sample.
Version 4 ends a deferred Breenix sample's wait at the last settle, polling
`/proc/breenix/reclaim` without a sleep, where version 3 polled the frame census
once a millisecond. Version 5 times the boundary `/proc/stat` read in each
fork-exec sample that waits on reclamation, on both guests. Version 6 ends the
walk fixture with a second untimed `sync(2)` on both guests (`disk.walk`).
Comparisons across these versions measure changes to the instrument.

```sh
python3 userspace/commands/bbench/geomean.py LINUX_SERIES BREENIX_SERIES \
    [--before LINUX_SERIES BREENIX_SERIES]
```

prints the OS table's geomean as the headline, then each other table's. Each row's
ratio is the one `breenix-pair-geomean.py` uses: a paired sitting's paired median
(the median of its round ratios, Breenix over Linux for times and Linux over Breenix
for throughput, from the sidecar's `paired.rows`), or for an unpaired run the ratio
of the pooled medians, inverted for throughput. A table's geomean is
exp(mean(log ratio)) over its rows. A paired sitting's 95% intervals are percentile
bootstraps over its rounds: each of 10,000 iterations draws the rounds with
replacement, one draw shared by a table's rows, and takes each row's median of the
drawn ratios and the table's geomean of those. Each table draws separately, so a
row with missing rounds in one table does not enter another table's draws. With
`--before`, a row moved only when its two intervals do not overlap; otherwise it
prints "no change".

## Series and provenance

`vigil-cli breenix bench record` refuses a series whose text fields break its
rules: hardware at most 200 characters, kernelCommit and userlandCommit 64,
toolchain 200, session 120, note 400, a row's title 200, cache 300 and reason
400, each a single line with no IPv4 literal, host name, URL or credential-like
text. `vigil_rules.py` ports those checks and `series.write_series` fits the 9
text fields to them, replacing addresses and hosts and shortening with an ellipsis.
Credential-like text is removed whole, from the series and the sidecar: a private
key through its END marker, an assigned value to its closing quote or the next
space, and a bearer or GitHub token to the next space.
The full provenance goes to `<id>.provenance.json` beside each series: the image
URL and SHA-256, the full `uname`, the full VM shape, each boot's launch profile,
the root's mount line for each boot whose setup passed, the TCP retransmission
counters at boot and after the network rows, the restart notes, the distinct
errors of each row's failed attempts (`failures`), and the original of any
shortened field. The note names that file. A row measured on some attempts and
not on others gives the number that failed and their errors as its reason.
`test_vigil_limits` writes both series from a run with long provenance and
checks them against those rules, and checks that a dummy token, quoted password
and private-key body appear in neither file.
