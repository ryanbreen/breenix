# Phase 3 box-speed gap plan: each ARM64 row to at most 1.2x Linux

Written December 1, 2026, about 5:00 to 7:00 PM ET, under rulings DEV-125(3) and DEV-153(4). This is a plan. It changes no code and ran no boots.

## 1. Summary

- **Where we are.** The newest ARM64 QEMU pair (`rig-toolchain-20261201`, kernel and userland at 7fdee0ac4, recorded 9:10 AM ET) measured 35 rows in both halves. 13 rows are at or under 1.2x. 22 are over. The geometric mean of the 35 ratios is **1.686x**.
- **What still costs the time** (each is attributed to code in section 5):
  - **BreenFS metadata.**
    - The name and attribute cache that F10 added holds 512 names and 1,024 attribute records. Each commit install invalidates the whole cache. The small-files case touches 10,000 files.
    - Each create or unlink still takes about 23 µs of kernel CPU in B-tree edits, node re-packing and replay.
    - Each fsync re-reads about as many metadata blocks as it writes.
  - **Mapping churn in the compile rows.**
    - bcc makes 69,068 mmaps, 67,968 munmaps and 20,972 mprotects. Linux makes 507, 222 and 199 for the same build.
    - Each of our calls is O(number of mappings): 26 to 37 µs per call in bcc.
    - Our libc gives each block over 32 KiB, and each over-aligned block, a mapping of its own, and unmaps it on free.
  - **The dynamic loader.** librustc_driver carries 281,474 RELATIVE and 16,148 symbolic relocations with BIND_NOW. ld-breenix pushes each through a generic per-entry path. That is about 6 ms of the 9.3 ms `rustc -vV` row.
  - **Our libc's futex traffic.**
    - `pthread_cond_signal` issues a FUTEX_WAKE even when no thread waits.
    - Rust std on Breenix routes its Mutex, Condvar and thread parking through pthread.
    - The cargo build makes 54,251 futex calls on Breenix against 1,712 on Linux.
  - **Copies and writeback.**
    - Kernel/user copies move one 8-byte word per loop iteration.
    - Block writeback copies through 4 KiB bounce frames allocated and freed per request, in 64 KiB runs, with 512 KiB in flight.
  - **Compiler user time.** bcc spends 9.3 user CPU-s on Breenix against 7.4 on Linux. The two rows run different builds of the compiler, so part of this may not be the OS at all (measurement T-C).
- **The plan:** 18 fixes in two lanes that share no subsystem, plus six targeted measurements (section 9).
  - Top five by geomean drop per hour: **D1** (RAM-sized name and attribute cache), **L1** (loader relocation fast paths), **K1** (wide user copies), **M2** (malloc fast path) and **K5** (fault path).
  - The model predicts the geomean at **1.370x** after those five and **1.077x** after the whole list.
- **What the plan cannot promise** (section 8): after the whole list, the model still leaves 14 of the 22 rows over 1.2x.
  - 7 of them land between 1.21x and 1.27x, which is inside the model's error.
  - 7 are clearly over: `disk.unlink`, `disk.create`, `memory.driver-mmap`, `disk.sequential-write`, `compile.yes-dev-box` and both scp rows. The reasons:
    - The metadata engine needs the on-disk format decision (D3) and still predicts about 1.75x.
    - Half of driver-mmap's 7 µs is unexplained by the instrument.
    - The scp rows have no Breenix profile.
    - The sequential-write comparison rests on a noisy Linux half.
    - The compile rows depend on the compiler-build question.

## 2. Inputs, coverage and method

- **Breenix profile:** `phase3-attrib-out/breenix/SUMMARY.md` and the per-row `report.json` beside it.
  - Run `prof3-20261201a` on main 65d531d4a, 5:02 to 5:04 PM ET, with the merged ARM64 profiler (`profile` feature).
  - The profiler records 4 kHz PC samples, per-syscall counts and entry-to-exit CNTVCT time, page faults by kind, and context switches.
  - 20 of 22 rows over 1.2x are profiled. The profiler's overhead on rows was 0.77x to 1.23x.
- **Missing on the Breenix side: `network.scp-upload` and `network.scp-download`.** Profile mode cannot wrap a transfer driven from the Mac (`PROFILE_CASES`, `userland/bbench/profile_rig.py`). Those two rows are attributed only from the unprofiled pair and from code. Measurement T-F is the fix.
- **Linux black box:** `phase3-attrib-out/linux/SUMMARY.md`. 22 of 22 rows are covered, each by one plain run, one `strace -c -f` run and one `perf stat` run (software events only).
  - Linux was measured only by running its binaries. No Linux, BSD, glibc, musl or BusyBox source was read for this plan.
  - `strace -c` slows each call and includes time blocked, so its seconds compare call counts and gross shape, not per-call cost. Row walls come from the plain runs.
  - Linux counters cover the bench process tree. Breenix's profile is system-wide, so its tables also show daemons (blogd's sleeps, bsshd). The comparison tables below drop `nanosleep`, `ppoll` and `wait4` for that reason.
- **Ratio history:** Vigil's ARM64 QEMU series, 104 pairs from Nov 27 6:34 PM ET to Dec 1 9:10 AM ET (`vigil-cli breenix bench show`, JSON in `phase3-attrib-out/bench-show.json`). The four self-host build rows (`compile.bcc`, `bld`, `bmake`, `bobj`) first appeared in the newest pair (#3429).
- **Previous plan:** `docs/plans/speed-gap-plan-20261130.md`. What landed is in section 4.
- **Instrument bias:** on the profile kernel, munmap, mprotect, fixed mmap and execve run `profile::MappingChange` inside their timed scope (`kernel/src/arch_impl/aarch64/syscall_entry.rs:135`, `167-177`, `262`, `273`). Its `images_of` walk is 11.1% of bcc's kernel samples. The compile figures below are net of it.
- **Model:** `phase3-attrib-out/plan-work/model.py`.
  - Each row over 1.2x is split into shares of its Breenix time, from the profile.
  - Each fix multiplies the shares it reaches. Predictions floor at parity (1.0x), as in the previous plan.
  - Fixes are ranked greedily by drop in the 35-row log geometric mean per hour. A fix whose prediction rests on an unsettled measurement is ranked at half weight.
  - The shares and multipliers are judgements from the profile and the code. Read each predicted ratio as ±15%.
- **Rulings followed:** DEV-27 (general mechanisms only: no QEMU- or benchmark-specific shortcuts, no weakened durability) and DEV-121, DEV-125 and DEV-153.

## 3. The 35 measured rows

Ratio = Breenix/Linux for time rows, Linux/Breenix for MB/s rows, so above 1 is slower than Linux. "First" and "best" come from Vigil's ARM64 QEMU pairs.

| # | Row | Breenix median | Linux median | Ratio now | At or under 1.2x | First ARM64 pair | Best pair | Pairs | Plan's predicted ratio |
|---:|---|---:|---:|---:|:---:|---:|---:|---:|---:|
| 1 | `disk.stat` | 71 ms | 5.62 ms | **12.64x** |  | 81.09x (11-27) | 10.47x | 84 | 1.24x |
| 2 | `disk.unlink` | 273 ms | 27.5 ms | **9.96x** |  | 49.13x (11-27) | 9.72x | 84 | 1.74x |
| 3 | `disk.create` | 350 ms | 43 ms | **8.15x** |  | 32.86x (11-27) | 8.13x | 84 | 1.75x |
| 4 | `memory.driver-mmap` | 7.17 µs | 1.12 µs | **6.37x** |  | 269220.37x (11-27) | 3.06x | 68 | 4.22x |
| 5 | `disk.fsync` | 2.61 ms | 0.649 ms | **4.03x** |  | 8.34x (11-27) | 2.45x | 80 | 1.25x |
| 6 | `disk.sequential-write` | 1.32 s | 350 ms | **3.77x** |  | 28.00x (11-27) | 2.37x | 77 | 1.53x |
| 7 | `compile.rustc-vv` | 9.33 ms | 3.38 ms | **2.76x** |  | 70.92x (11-27) | 2.47x | 80 | 1.27x |
| 8 | `process.rustc-first-output` | 7.73 ms | 2.81 ms | **2.75x** |  | 83.41x (11-27) | 2.42x | 80 | 1.03x |
| 9 | `disk.walk` | 3.29 ms | 1.28 ms | **2.58x** |  | 6.11x (11-27) | 2.58x | 73 | 1.21x |
| 10 | `memory.malloc-1t` | 11.3 ms | 5.35 ms | **2.12x** |  | 178.53x (11-27) | 2.02x | 72 | 1.21x |
| 11 | `network.scp-upload` | 146 ms | 70.8 ms | **2.06x** |  | 2.15x (11-27) | 1.11x | 68 | 1.73x |
| 12 | `compile.yes-dev-box` | 262 ms | 128 ms | **2.05x** |  | 33.99x (11-27) | 1.99x | 79 | 1.42x |
| 13 | `compile.hello-object` | 17.4 ms | 8.74 ms | **1.99x** |  | 45.48x (11-27) | 1.88x | 80 | 1.22x |
| 14 | `compile.bcc` | 14.6 s | 7.38 s | **1.97x** |  | 1.97x (12-01) | 1.97x | 1 | 1.14x |
| 15 | `memory.malloc-4t` | 12.9 ms | 6.65 ms | **1.94x** |  | 758.29x (11-27) | 1.73x | 68 | 1.14x |
| 16 | `disk.sequential-read` | 83.3 ms | 43.8 ms | **1.90x** |  | 89.53x (11-27) | 1.56x | 77 | 1.00x |
| 17 | `network.scp-download` | 167 ms | 99.3 ms | **1.68x** |  | 2.87x (11-27) | 1.45x | 68 | 1.49x |
| 18 | `compile.bobj` | 517 ms | 312 ms | **1.66x** |  | 1.66x (12-01) | 1.66x | 1 | 1.21x |
| 19 | `compile.bld` | 3.91 s | 2.54 s | **1.54x** |  | 1.54x (12-01) | 1.54x | 1 | 1.09x |
| 20 | `compile.bmake` | 4.97 s | 3.28 s | **1.52x** |  | 1.52x (12-01) | 1.52x | 1 | 1.07x |
| 21 | `network.tcp-host-to-guest` | 692.5 MB/s | 996.2 MB/s | **1.44x** |  | 11.15x (11-27) | 1.27x | 68 | 1.02x |
| 22 | `memory.anonymous-touch` | 45.4 ms | 33.6 ms | **1.35x** |  | 2.28x (11-27) | 1.10x | 68 | 1.00x |
| 23 | `compile.cargo-noop` | 6.38 ms | 5.88 ms | **1.08x** | yes | 67.56x (11-27) | 1.00x | 75 | unchanged |
| 24 | `ssh.hmac-sha256-o3` | 336 MB/s | 354.4 MB/s | **1.05x** | yes | 1.12x (11-27) | 0.98x | 68 | unchanged |
| 25 | `ssh.hmac-sha256-oz` | 343.2 MB/s | 348.7 MB/s | **1.02x** | yes | 1.07x (11-27) | 0.87x | 68 | unchanged |
| 26 | `network.tcp-guest-to-host` | 382.5 MB/s | 387.3 MB/s | **1.01x** | yes | 6.17x (11-27) | 1.00x | 68 | unchanged |
| 27 | `memory.copy-bytes` | 18.7 ms | 18.5 ms | **1.01x** | yes | 1.02x (11-27) | 0.92x | 69 | unchanged |
| 28 | `ssh.aes256-gcm-o3` | 99.39 MB/s | 99.74 MB/s | **1.00x** | yes | 1.04x (11-27) | 0.95x | 68 | unchanged |
| 29 | `ssh.aes256-gcm-oz` | 72.45 MB/s | 72.35 MB/s | **1.00x** | yes | 1.06x (11-27) | 0.96x | 68 | unchanged |
| 30 | `process.getpid` | 80 ms | 107 ms | **0.75x** | yes | 4.30x (11-27) | 0.73x | 73 | unchanged |
| 31 | `compile.yes-release` | 624 ms | 1.06 s | **0.59x** | yes | 14.98x (11-27) | 0.58x | 78 | unchanged |
| 32 | `memory.driver-map-touch` | 1.04 ms | 1.83 ms | **0.57x** | yes | 156.54x (11-27) | 0.49x | 68 | unchanged |
| 33 | `memory.driver-touch` | 1.03 ms | 1.83 ms | **0.57x** | yes | 3.01x (11-27) | 0.49x | 68 | unchanged |
| 34 | `process.fork-exec` | 0.1 ms | 0.187 ms | **0.53x** | yes | 12.06x (11-27) | 0.49x | 83 | unchanged |
| 35 | `ssh.round-trip` | 17.2 ms | 55.5 ms | **0.31x** | yes | 0.62x (11-27) | 0.27x | 68 | unchanged |
| - | `memory.copy` | deferred | deferred | not measured | | | | | - |
| - | `network.bsync-upload` | deferred | deferred | not measured | | | | | - |

A note on the history. Several rows' best ratio came from a pair whose Linux half ran slow, not from a faster Breenix:

| Row | Breenix median over the last six pairs | Linux median over the last six pairs |
|---|---|---|
| `disk.sequential-write` | 1.29–1.38 s | 0.35–0.58 s |
| `network.scp-upload` | 0.145–0.149 s | 0.071–0.132 s |

`disk.fsync` on Breenix drifted from 1.94 ms (F10's after half, 4525eaef) to 2.61 ms (7fdee0ac).

- The eight merges between them change no BreenFS file. Their one block-cache change (#3421, DEV-139) adds a clean-cache release that only the suite memory reading calls (`kernel/src/test_control.rs:249`).
- This plan therefore treats the drift as run-to-run spread; the newest pair's samples span 2.34 to 2.86 ms.
- Measurement T-G covers this and the Linux-half spread above.

## 4. The previous plan: what landed and what it predicted

| Fix | PR | Merged (ET) | Status |
|---|---|---|---|
| F1 libc.so ships current libc | #3399 | Nov 30 11:05 AM | landed |
| F2 kernel mem routines | #3400 | Nov 30 11:24 AM | landed |
| F8 ld-breenix GNU hash | #3401 | Nov 30 1:23 PM | landed |
| F4 async lifecycle records | #3403 | Nov 30 1:28 PM | landed |
| F9 libc thread caches | #3407 | Nov 30 4:23 PM | landed |
| F6 lazy mmap, fault-around | #3406 | Nov 30 4:24 PM | landed |
| F16 rwlock without sched_getscheduler | #3411 | Nov 30 7:28 PM | landed |
| F5 hardware CRC-32C | #3408 | Nov 30 8:16 PM | landed |
| F3 lean syscall return | #3412 | Nov 30 10:10 PM | landed |
| F13 virtio-blk notify | #3416 | Nov 30 11:56 PM | landed |
| F10 name and attribute cache | #3417 | Dec 1 12:23 AM | landed |
| F7 lazy exec, F11 BreenFS foreground waits, F12 fsync log tree, F14 virtio-net RX, F15 direct cache copies | - | - | not started; DEV-137 closed phase 1 at about 1.66x without them |

Against that plan's "after the whole list" column:

- **Met or beaten:**
  - `process.fork-exec` 0.53x (predicted 1.80x); `compile.yes-release` 0.59x (1.73x); `process.getpid` 0.75x (2.15x); `compile.cargo-noop` 1.08x (2.36x).
  - `compile.rustc-vv` 2.76x (3.47x); `compile.yes-dev-box` 2.05x (2.90x); `compile.hello-object` 1.99x (2.16x).
  - `disk.walk` 2.58x (3.02x); `disk.sequential-write` 3.77x (4.56x); `memory.malloc-4t` 1.94x (1.92x).
- **Missed:**
  - `disk.stat` 12.64x (predicted 5.67x). F10's cache is far smaller than the working set and is invalidated at each commit install (section 5, S1).
  - `disk.create` 8.15x (4.54x) and `disk.unlink` 9.96x (7.89x). F11 did not run.
  - `memory.driver-mmap` 6.37x (2.14x). See section 6.
  - `memory.malloc-1t` 2.12x (1.50x). The fast path's own cost (section 5, U2).
  - `disk.sequential-read` 1.90x (1.32x). F15 did not run, and the copy routine (K1) was not on that list.
  - `network.tcp-host-to-guest` 1.44x (1.14x). F14 did not run.
  - `memory.anonymous-touch` 1.35x (1.20x).

## 5. Mechanisms, attributed code-first

Each mechanism below is read from our source. Line numbers are at main 65d531d4a.

### U1. libc maps large and over-aligned blocks one by one

- `libs/libbreenix-libc/src/stdlib/malloc.rs:52-69`. A request over the largest size class goes straight to `map(size + HEADER)`. The classes are 16 B to 32 KiB (`alloc_cache.rs:12`, `CLASSES = 12`).
- `malloc.rs:103-109`. `free` unmaps it immediately.
- `malloc.rs:150-175`. An alignment above 16 bytes, from posix_memalign, aligned_alloc or memalign, gets a mapping of its own, whatever its size. Rust's `System` allocator sends over-aligned layouts there.
- `malloc.rs:140-145`. `realloc` of a mapped block allocates a new mapping, copies and unmaps. It does not grow in place.
- Effect: each fresh mapping is zero-filled again on first touch. bcc takes 816,927 anonymous zero-fill faults on Breenix, against 167,175 page faults in total on Linux. Which callers issue bcc's 69,068 mmaps is not recorded by the profiler (measurement T-A). 20,972 mprotects do not come from malloc at all: libc's only internal mprotect is the thread-stack guard (`pthread.rs:288`).

### U2. The malloc fast path pays atomics and headers on each call

- `libs/libbreenix-libc/src/stdlib/alloc_cache.rs:128-133`. Each pop and push enters the thread cache with an acquire compare-exchange and leaves it with a release store, because a raw clone can share the thread's descriptor (`alloc_cache.rs:125-126`).
- `malloc.rs:55-58`. Each block also carries a 16-byte header (size and tag), and `free` reads it back (`malloc.rs:99-102`).
- `malloc-1t` spends 23 of 46 user samples in `free` and 17 in `allocate`. That is 11.3 ns per malloc/free pair against Linux's 5.3 ns.

### U3. Futex traffic from our libc and from std's pthread path

- `libs/libbreenix-libc/src/pthread.rs:2159-2166`. `cond_wake` increments the sequence and calls `FUTEX_WAKE` without first reading `waiting`, the waiter count it maintains at `2208` and `2229`.
- `pthread.rs:1633-1686`. `plain_take` sets the waiter bit and sleeps after a single failed compare-exchange. It does not spin first, so a lock held for a few hundred nanoseconds costs a sleep and a wake.
- The Rust fork's `library/std/src/sys/sync/mutex/mod.rs:2-22` lists the targets that use std's futex Mutex. `breenix` is not among them and falls to `pthread`, and Condvar, RwLock and thread parking follow the same selection. So std's locks and park/unpark calls in cargo and rustc go through the two paths above.
- The allocator's central lock uses the same sleep-at-once protocol (`alloc_cache.rs:213-265`).
- Counts: Breenix vs Linux futex calls are yes-dev-box 54,251 vs 1,712; bobj 7,210 vs 936; bcc 19,015 vs 1,494; hello-object 1,002 vs 507.

### U4. ld-breenix relocates through a generic per-entry path

- `libs/ld-breenix/src/object.rs:766-830`. For each RELA and PLT entry, `relocate_impl` decodes the entry with bounds checks, maps its address through `Image::address`, matches the relocation kind and calls a write closure. RELATIVE entries take the same path as symbolic ones.
- `object.rs:524-559`. Symbolic entries go through `lookup_symbol` with a name compare per candidate.
- The staged `librustc_driver-0db8d0877f796b37.so` (llvm-readelf on the stage input) has FLAGS `BIND_NOW` and RELACOUNT 281,474: 281,474 RELATIVE, 10,515 JUMP_SLOT, 4,465 ABS64, 1,168 GLOB_DAT and 6 TLSDESC.
- User samples in `rustc -vV`: 25 of 29 are in ld-breenix (`Object::symbol` 7, `OnceCell::try_init` 5, `Image::address` 4, `lookup_symbol` 4, `bcmp` 3), about 6.3 ms. Linux's whole invocation used 0.98 ms of user CPU.

### K-a. Kernel/user copies move one word per iteration

`kernel/src/syscall/userptr.rs:97-143` (read from user) and `144-193` (write to user). The ARM64 routines copy 8 bytes per iteration with `LDTR`/`STTR`, which have no pair form, and check for a page edge at each 4 KiB boundary. The 1 GiB `sequential-read` row is 1,129 read calls that are pure copy: 80 ms of sampled CPU, about 13 GB/s. `memory.copy-bytes` shows user-mode memcpy on the same VM at about 54 GB/s, at parity with Linux.

### K-b. Mapping calls scan the whole VMA list

- `kernel/src/memory/address_space.rs:32`. The VMAs are a sorted `Vec<Vma>`.
- Each mmap computes `mapped_bytes` and `data_bytes` by summing the whole VMA list (`kernel/src/process/limits.rs:190-200`, `213-227`; called from `syscall/mmap.rs:375-394`). It also scans the whole list in `range_is_mapped` and `covered_bytes` (`mmap.rs:349-367`).
- `unmap_range` iterates the whole list several times (`mmap.rs:1050`, `1080`, `1101`, `1126`, `1132`), and `Vec::remove` and `insert` shift it (`1110-1112`).
- The per-call cost grows with the process's mapping count: mmap is 2.3 µs and munmap 5.1 µs in yes-dev-box, against 26.2 µs and 36.6 µs in bcc.
- The top kernel functions in bcc are `unmap_range` (27.9%), `clear_for_mapping` (19.0%), `images_of` (11.1%, instrument only), `within_limits` (8.7%) and `SpaceMut::data_bytes` (2.9%).

### K-c. Anonymous faults: one page per exception, zeroed on the spot

`kernel/src/memory/anon_map.rs:164-178` allocates and zeroes a frame inside the fault. Each 4 KiB first touch is one synchronous exception. The VMA lookup is already a binary search (`anon_map.rs:149-152`).

- `memory.anonymous-touch`: 65,559 zero-fill faults at 0.574 µs is 37.6 ms of the 45.4 ms row. Linux takes 65,673 faults in about 31.6 ms of system time, about 0.48 µs each.

### K-d. No user-mode clock

`libs/libbreenix-libc/src/lib.rs:1568-1580`. `clock_gettime` makes a syscall on each call. `Instant::now()` therefore enters the kernel twice around each timed interval. Linux's strace shows no clock_gettime calls for the same binaries.

### K-e. TCP receive returns per lease and wakes per segment

`kernel/src/socket/tcp.rs:155-201`. `recv_user` delivers one lease and returns unless `MSG_WAITALL` is set. `tcp-host-to-guest` makes 19,204 `recv_from` calls for 32 MB (1.7 KB each) against Linux's 516 (62 KB each). `TcpSock::recv_user` itself is 49.6% of kernel samples, and interrupts are 20.9% of the window's CPU.

### S1. The name and attribute cache is a fixed 512 + 1,024 entries and is dropped at each install

- `kernel/src/fs/vfs/path_cache.rs:17-19`: `WAYS = 4`, `NAME_SETS = 128`, `INODE_SETS = 256`. That is 512 name bindings and 1,024 attribute records, system-wide, in static arrays.
- `path_cache.rs:154-156`. `invalidate_view` bumps the mount revision, which retires the whole cache. BreenFS calls it each time replay installs a new open view (`kernel/src/fs/breenfs/vfs.rs:2081`, `2093`). That happens at each commit while the 10,000-file create runs.
- `newfstatat` therefore still averages 7.6 µs in the kernel. Linux's whole stat row is 0.56 µs per file.

### S2. Foreground metadata edits: lock passes, replay and per-edit node work

- `kernel/src/fs/breenfs/vfs.rs:3864-3878`. Each operation pass takes the mount state lock and materializes first.
- `vfs.rs:3886-3930`. Read-only operations run in passes.
- `vfs.rs:2065-2110`. Replay re-applies each accepted edit to the next generation's view.
- The edits themselves decode, change, re-pack and re-checksum whole 16 KiB nodes (`format.rs:6`): `btree::Edit::pack`, `rebalance` and `plan`, `OrderedMap` operations, and `breenix_kmem_memcpy` (11.3% of small-files' kernel samples).
- DEV-134's warm measurement at 35dc0836a counted 411,696 `foreground_lock` acquisitions for 10,105 creates (about 40 per create), with 17 µs of lock wait per create.
- Now: `unlinkat` uses 23 µs and `openat(O_CREAT)` 22 µs of sampled kernel CPU per call. The small-files window switches context 33,712 times for about 30,000 operations.

### S3. Committed nodes are read back from the device

- `kernel/src/fs/breenfs/node_cache.rs:424-436`. After a commit, `retire_overwritten` only removes old entries.
- `node_cache.rs:459`. A view sees the pending commit's buffers only while it is unpublished.
- The decoded cache is filled only by reads, so the newly written nodes are not in it. The decoded cache is also capped at 4 MiB system-wide (`node_cache.rs:24`, about 256 nodes of 16 KiB).
- `disk.fsync` makes 514 read requests (8.0 MiB) and 587 write requests (8.4 MiB) for 34 fsyncs of 4 KiB appends. That is about 15 node reads per fsync, matching about 17 node writes. `decode_verified_node` is 9.1% of that case's kernel samples.

### S4. A commit writes a whole generation with two flushes

`kernel/src/fs/breenfs/commit.rs:515-656` writes data runs, nodes and the superblock ring:

- the data and nodes go out, then they are flushed;
- the superblock writes go out, then a second flush.

The ordering is what makes the commit durable. Each 4 KiB fsync therefore costs about 17 node writes, 2 flushes and the read-back from S3. The fsync window is 88% idle.

### S5. Writeback copies through bounce frames in small runs

- `kernel/src/drivers/virtio/block_mmio.rs:3-8`. Each chain slot owns data frames "allocated one by one".
- `block_mmio.rs:512-518`. Frames are 4 KiB (`DMA_DATA_SIZE`), and at most 512 KiB is in flight (`DATA_BUDGET_BYTES`).
- `kernel/src/block/cache.rs:163`. Writes are cut into 64 KiB runs (`RUN_BYTES`). File data goes through `write_uncached` → `write_direct` (`cache.rs:1588-1618`; `commit.rs:582-586`).
- `sequential-write` sends 16,630 write requests for 1,029 MiB (63 KiB average) with 669 ms of summed wait. Its kernel-thread CPU (0.644 CPU-s of a 1.33 s row) is led by:
  - `memory::large::deallocate` 17.0%
  - `breenix_kmem_memcpy` 16.8%
  - `crc32c::update_hardware` 16.0%
  - `frame_allocator::allocate_claimed` 13.8%

### S6. CRC-32C runs as a single dependency chain

`kernel/src/fs/breenfs/crc32c.rs:161-166`. `update_hardware` folds the buffer through one chain of `crc32cx` instructions. Each instruction waits on the previous result.

### S7. Each getdents runs a full operation pass

`kernel/src/fs/breenfs/vfs.rs:6815-6825` (and `3972`, `7802`). Each `getdents64` takes the lock-and-pass path and range-scans the directory's B-tree from the cookie. `OrderedMap::range` is the third kernel function in `disk.walk`'s profile.

### T1. The compile rows compare different compiler builds

The rows run two different compiler builds:

- **Breenix:** our fork a763a7dd7 (`rustc 1.90.0-dev`), built by our toolchain pipeline. `toolchain/rust-host` has no profile-guided-optimization setting.
- **Linux:** the Rust project's distributed nightly 706f244db, which is our fork's upstream base.

User CPU for the same work is 9.33 s vs 7.40 s for bcc (1.26x), 3.42 vs 2.92 s for bld (1.17x), 4.34 vs 3.69 s for bmake (1.18x) and 0.42 vs 0.30 s for bobj (1.38x). ld-breenix and libc.so account for only about 4% of those user samples. How the distributed binary was optimized is a property of that build, not of Linux. Measurement T-C separates the two causes.

### N1. bsshd's ChaCha20 is scalar (unprofiled rows)

`libs/libbreenix/src/ssh/kex.rs:36` offers ChaCha20-Poly1305 first. `libs/libbreenix/src/crypto/chacha20.rs:16-41` computes one 64-byte block at a time in scalar code. A search of `libs/`, `userland/` and `userspace/` finds no use of NEON or the ARMv8 crypto instructions. This is the only code-level lead for the scp rows, and its size is unmeasured.

## 6. Each row over 1.2x

Each table lists Breenix's top non-sleep syscalls by sampled CPU, with Linux's count for the same call. Breenix CPU is the whole profiled case window on 4 CPUs. Rows that share a case share its tables.

### disk.stat, 12.64x (71.0 ms vs 5.62 ms)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 693 ms, 4 CPUs) | 6.3 ms | 561.2 / 0.7 / 258.4 / 16.2 ms | 1924 ms | 33,712 | zero-fill 1,022, file 0, COW 18 |
| Linux (bench process tree) | 5.9 ms | 74.3 ms system (perf stat) | - | 11 | 605 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| unlinkat | 10,101 | 269.86 ms | 26.72 µs | 234.9 ms | 10,101 | 72.93 ms |
| openat | 10,134 | 287.33 ms | 28.35 µs | 225.0 ms | 10,131 | 75.90 ms |
| newfstatat | 10,011 | 76.09 ms | 7.60 µs | 62.2 ms | 10,019 | 37.21 ms |
| write | 10,004 | 36.82 ms | 3.68 µs | 30.9 ms | 10,002 | 48.10 ms |
| fsync | 8 | 87.74 ms | 10966.92 µs | 1.9 ms | 2 | 0.08 ms |
| close | 10,131 | 2.48 ms | 0.25 µs | 2.4 ms | 10,123 | 33.76 ms |
| mkdirat | 102 | 2.21 ms | 21.63 µs | 1.4 ms | 101 | 1.20 ms |
| renameat | 2 | 2.47 ms | 1237.42 µs | 0.7 ms | 1 | 0.02 ms |

1. **Where the time goes.** The row is 10,000 `newfstatat` calls at 7.6 µs each in the kernel. Linux's whole row is 0.56 µs per stat. The call count matches Linux's `statx` count, so the gap is per-call cost. User time is negligible on both sides.
2. **Mechanism:** S1. With 512 name slots for 10,000 files and a full invalidation at each install, most stats miss and walks BreenFS through S2's lock-and-pass path.
3. **Design (D1):**
   - Name and attribute caches sized from RAM, grown and shrunk with memory pressure: hash tables with per-bucket LRU, not static sets.
   - Writers keep invalidating by name and inode (`invalidate_name`, `invalidate_attrs`).
   - A writable mount's install moves no name: replay re-applies edits already reflected in the cache. So the install need not bump the revision. A read-only observer's view change and a failed replay still invalidate the whole cache.
   - The commit install invalidates the inode affected by a preparation trim and keeps it uncached until scratch-view adoption. The next stat can help adopt the trim. Timestamp producers already retire their snapshots, and a scratch refill applies or inherits pending stamps before returning. This removes the sort and membership checks on the refresh path. A moved directory's descendants remain keyed by their immediate parents, so invalidating the two bindings cuts off the old path without traversing the subtree.
   - A shrink that hides frozen pages invalidates the inode immediately and defers attribute refills until replay swaps in the new view because draining those pages can leave extents for a later trim batch and change `st_blocks` at the swap.
   - DEV-155 and DEV-157 extend D1 through the pathname syscalls. Stat, lstat and fstatat use the same native attribute snapshot and stat encoder, and access applies its chosen credentials to that snapshot. The snapshot preserves the backend device ID across bind aliases.
   - Entry and create probes need terminal metadata and a retained parent. For an ordinary BreenFS unlink, namei hands the final name and retained directory to the backend before the probe. The backend checks parent access, sticky ownership and victim kind on the inodes used by the edit, including after reservation waits. Directory victims fall through to the mount-aware walk, as do trailing slash paths and other backends. A transient refusal also falls through so the syscall keeps its existing revalidation and retry. Create checks absence under mutation exclusion, reads the parent once, and captures cache versions before releasing exclusion. The subsequent name and attribute fills can allocate frames outside exclusion. A write updates an existing attribute snapshot and retires older observations in one set scan.
   - A successful write uses only the combined cache replacement under mount exclusion because it also invalidates the old snapshot when no complete replacement is available.
   - A terminal binding is checked again after reading the inode's versioned attributes. A stale binding or attribute generation takes the backend lookup and pins the selected incarnation. Mount crossings still come from the live mount table.
   - The ordinary walk can reuse the native mount root pin. Its previous root open entered BreenFS on warm child bindings, affecting stat and the opens timed by directory walk. The simple native stat path checks search permission and mount topology using cached directory snapshots and returns terminal attributes without constructing a physical pathname. It uses the ordinary walk for ancestry, symlinks and mount crossings. Profile builds count and time whole cache-only stat answers and fallback calls.
   - The anchor helper returns the attributes it read with the pin so a cold walk uses the same observation for cache admission and pathname validation. The component walk also uses the attributes returned with a retained child for the next search-permission check or the final result. Mount entry, symlinks and ancestry changes resolve the attributes for their new frame.
   - Each name set retains up to two directory pins. Op 6 releases both sets' backing frames, retries if a frame allocation is in flight, and drains the released pins' BreenFS bookkeeping in batches until empty before releasing slab and span caches. The slot-directory ceiling still needs a reclaimable RAM-sized replacement (#3447).
   - Prediction: a hit costs entry, 2-3 hashed component lookups, an attribute copy and the 128-byte copy-out, about 0.6–0.7 µs. **12.64x → 1.24x.**

The first D1 profile reported 4.36 µs per stat and counted component bindings. Its mount-pass samples include the root open. D4 can remove rereads in the miss and fsync paths, while a cache-only stat performs no decoded-tree read. D2 still reaches the create and unlink cost exposed by their B-tree edit and replay samples. Keep their targets provisional until the D1 pair and whole-stat split give the remaining budgets.

<!-- claim-lint:ok: ARM64 QEMU baseline 20261202T003745Z-qemu-94655 at 968850bea and the score in target/d1-evidence/breenfs-main-20261201. -->
The BreenFS-root baseline at `968850bea` reproduced both memory shortfalls (148 and 537 pages), 301 additional file page-cache frames in files-io, and the clean-marker unlink-reclaim failure. These measurements predate D1. The ext2 sequence remains the acceptance gate for the shared pathname changes.

#### DEV-161 targeted follow-up

- Main takes the victim-name set lock for invalidation and advances the parent and victim attribute-set revisions atomically. D1 keeps the name invalidation, with up to 12 ways instead of four, and takes two attribute-set locks with up to 16 ways each to retire exactly the changed inodes. These invalidations use the resident sets. D1's former terminal probe searched the name set and, on a binding hit, the victim attribute set. A miss could open a VNode, install its touch clock and fill the two caches, allocating a frame for each vacant set. The second parent attribute read in the syscall was already on main, but D1 made it another larger set search. The ordinary BreenFS unlink now skips both the terminal cache probe and the second parent read. Its cache mutation is one name retirement and two attribute retirements under the mount exclusion. Retiring a name stops at its single binding.
- The timed walk opens each directory and enumerates it. The diff from main leaves `sys_getdents64`, `OpenFile::dirents`, BreenFS `parent`, `readdir_in_passes` and `read_directory` without pathname cache fills or invalidations. On the open path before this change, a warm two-component walk searched both child attribute sets twice and the cold anchor previously reread its attributes. The retained child and root snapshots now serve each component once in namei. Directory descriptor creation keeps its authorization check and ordinary opens still attach the touch clock for a newly opened VNode.
- The attribute probe returns the refill generation alongside the hit or miss because sampling the generation under the search lock avoids a second acquisition on a miss and still rejects a fill if a mutation advances the generation before insertion.
- A no-replay install clears the trim marker because its new view already incorporates the trim. Op 6 calls the existing retention share repeatedly and propagates a refusal so an incomplete reading can retry.
- The DEV-161 sitting selects only `small-files,walk` for both Breenix guests. The same rig and stamped inputs provide the ordinary ARM64 benchmark environment for detached main and D1. No Linux sample is needed for this ruling.

#### DEV-163 direct retirement and directory opens

- A name hash selects a set and a bucket in its page's index. The bucket points to the resident binding, so retirement takes one set lock and checks only that key. Fills can still choose among the set's ways and retain one directory pin. An inode number and mount offset select an attribute slot directly, keeping consecutive inode numbers in consecutive slots. Retirement advances that slot's atomic generation under the existing mount exclusion. Cached reads and fills reject observations from an older generation. A bucket collision can evict a name, and an inode-slot collision can retire an unrelated attribute observation, which then falls back to storage.
- An `O_DIRECTORY` open without creation uses existing pathname bindings and indexed attributes. The anchor and component misses use the backend without filling either pathname cache. Namei returns the pinned terminal inode and the attributes already read for it, so the syscall can check open permissions on that same observation. Directory descriptor starts, symlinks and mount crossings keep their normal resolution rules.
- The committed fsync check was removed because its publication-index event had no producer in the tree. The runner changes from `ab925cdf8` and `e84e79cd3` were reverted separately. The DEV-163 sitting used the saved Breenix-only runner outside the tracked diff.
- The DEV-163 sitting compared detached main `a14b6ebb3` with `73d84d314` using five Breenix samples per case. Unlink moved from 268.026 to 271.463 ms and walk from 3.646 to 5.761 ms. Both medians missed the gate. The host checks establish the cache work removed, and the whole-workload receipts leave the remaining timing difference unattributed.

#### DEV-163 review follow-up

- A host check on `44cd5f4ca` warmed a two-component directory path, then filled another directory in the ancestor's name set at a different index bucket. Backend name lookup counts were 0 on the initial warm open, 0 after a noncolliding fill, and 1 on each of four opens after the collision. The saved guest receipts measure whole-walk time, so the share due to collisions remains unknown. Changing the one-directory-per-set layout requires a DEV-39(2) ruling, and allowing directory opens to refill would require changing DEV-163's no-fill requirement.
- Ordinary BreenFS unlink retires the victim binding through one indexed check and the parent and victim attributes through two lock-free generation advances. Its three retirement calls also increment D1's shared `INVALIDATIONS` counter, which is absent from main's retirement path. The saved medians rose by 1.28% with overlapping ranges, and the receipts cannot distinguish the cost of those operations from other workload costs or host variance. DEV-163's timing gate keeps #3445 in draft.

#### DEV-165 directory pins, retirement counters and probe checks

- Each RAM-selected name set can pin two directories in its existing frame-backed name page. A pin fill consumes a free or file way until both pins are present. The next directory replaces the least recently used pin, with fills and successful binding lookups updating recency under the existing set lock. Directory-stream opens continue to leave misses unfilled.
- Two directories can share an index bucket. Each index byte holds two four-bit way selectors so this case fits the existing 12-way name page. A file uses the first selector and a live directory still wins a file-versus-directory collision. Unlink knows its victim is a non-directory and examines only the first selector. Rmdir and rename also resolve the second selector when needed so both directory pins remain individually revocable.
- Per-slot attribute generation metadata is allocated once for the same RAM-selected set count as the name cache. The immutable slot directory keeps the atomics addressable while reclaim releases and recreates backing pages. A failed metadata allocation selects a statically backed one-set cache so mount can proceed with the same generation protocol.
- `INVALIDATIONS` uses counters spaced 128 bytes apart to avoid adjacent CPU shards sharing a cache line on the benchmark host. The `fs-mutation-costs` report and the host write check consume the sum. Per-slot generation and set-lock ordering continue to provide coherency.
- The check-first fixture seeds an earlier attribute slot in the old search layout and supplies backing pages on the cold path. Instrumentation counts places examined for each lookup, including vacant slots in allocated pages. At `bf273c213` the warm path examined `[1, 1, 2]` versus the direct-index expectation `[1, 1, 1]`. The unlink check seeds a name-set collision and observes each examined record. The directory collision fixture observed `[1, 1, 1, 1]` backend lookups at `2944af457` and requires `[0, 0, 0, 0]`. Its third directory also exercises the LRU choice and exact-bucket alias.
- The matched ARM64 QEMU sitting tests the prediction that the additional pin removes the repeated walk fallbacks and that per-CPU counting removes shared counter traffic on unlink. The gate compares Breenix's own unlink and walk medians using ten receipts per case per half against detached main.

### disk.unlink, 9.96x (273 ms vs 27.5 ms) and disk.create, 8.15x (350 ms vs 43.0 ms)

These share the small-files case and its tables with `disk.stat`.

1. **Where the time goes.**
   - `unlinkat`: 10,101 calls, 26.7 µs mean, 23 µs sampled CPU per call.
   - `openat` (mostly O_CREAT): 10,134 calls, 28.4 µs mean, 22 µs CPU per call.
   - Linux's rows are 2.7 µs per unlink and 4.1 µs per create (with its 128-byte write).
   - Call counts match Linux's. Breenix switches context 33,712 times in the case window; Linux switches 11 times in the whole invocation.
   - BreenFS kernel threads use 0.26 CPU-s, and block I/O shows 778 reads (12.2 MiB) and 1,084 writes (51.8 MiB) for 10,000 files of 128 bytes each (1.3 MB of payload).
2. **Mechanism:** S2 (per-edit node work, replay, lock passes), plus S1 for the path lookups and S3 for re-reads.
3. **Design:**
   - D1 removes the lookups.
   - D4 removes the re-reads.
   - **D2:** foreground edits on decoded, mutable nodes. Encoding and checksums happen once per node per commit, not once per edit. The commit snapshot shares unchanged nodes by reference instead of replaying edits onto a copy. The commit worker does not hold the foreground lock while it prepares.
   - **D3:** a logical metadata intent log. Foreground operations append a record and update in-memory structures; the commit worker applies records to the B-trees in batches. This is F12 widened, and it is an on-disk format change (format v2), so it waits on the coordinator's call under DEV-125(3).
   - Prediction: **unlink 9.96x → 1.74x, create 8.15x → 1.75x** after D1, D4, D2 and D3.

### memory.driver-mmap, 6.37x (7.2 µs vs 1.1 µs)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 7 ms, 4 CPUs) | 0.0 ms | 0.6 / 1.1 / 2.7 / 0.4 ms | 23 ms | 215 | zero-fill 23, file 1,025, COW 18 |
| Linux (bench process tree) | 0.6 ms | 3.1 ms system (perf stat) | - | 3 | 1,163 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| munmap | 1 | 0.44 ms | 438.33 µs | 0.4 ms | 10 | 0.77 ms |
| fsync | 2 | 4.40 ms | 2199.46 µs | 0.0 ms | 2 | 0.09 ms |
| openat | 26 | 0.12 ms | 4.54 µs | 0.2 ms | 32 | 0.31 ms |
| newfstatat | 4 | 0.20 ms | 50.30 µs | 0.0 ms | 20 | 0.15 ms |
| mkdirat | 1 | 0.15 ms | 154.42 µs | 0.0 ms | 1 | 0.05 ms |
| renameat | 1 | 0.14 ms | 144.08 µs | 0.0 ms | 1 | 0.02 ms |
| read | 34 | 0.13 ms | 3.93 µs | 0.0 ms | 99 | 0.68 ms |
| exec | 1 | 0.10 ms | 95.04 µs | 0.0 ms | 2 | 0.07 ms |

1. **Where the time goes.**
   - The row is one `mmap` of a 64 MiB file between two `Instant::now()` calls (`userland/bbench/src/main.rs:127-132`; `userland/crates/bu-sys/src/bench.rs:68-90`).
   - The case's 13 mmaps have a maximum of 2.9 µs entry to exit. Two `clock_get_time` syscalls cost well under 1 µs together.
   - **About 4 µs of the 7.2 µs is not inside any accounted syscall**, and the 4 kHz sampler cannot see a 7 µs interval.
2. **Mechanism:**
   - K-d: two clock syscalls where Linux reads the clock in user mode.
   - The file mmap path: the process manager lookup (`syscall/mmap.rs:509-518`) and K-b's whole-list scans.
   - The rest is unattributed.
3. **Design (K2):**
   - A read-only time data page mapped into each process, plus libc clock reads from `CNTVCT_EL0` (enabled for EL0 through `CNTKCTL_EL1`), with a sequence counter for updates.
   - A lean file-mmap path that resolves the current process directly.
   - Prediction: **6.37x → 4.22x.** The plan cannot predict below that until T-D explains the missing 4 µs.

### disk.fsync, 4.03x (2.61 ms vs 0.65 ms per call)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 77 ms, 4 CPUs) | 0.3 ms | 2.2 / 0.3 / 27.0 / 6.0 ms | 273 ms | 3,528 | zero-fill 23, file 0, COW 18 |
| Linux (bench process tree) | 1.2 ms | 0.3 ms system (perf stat) | - | 67 | 141 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| fsync | 34 | 68.86 ms | 2025.16 µs | 0.4 ms | 34 | 0.61 ms |
| write | 34 | 6.61 ms | 194.50 µs | 1.1 ms | 34 | 0.23 ms |
| newfstatat | 4 | 0.21 ms | 53.15 µs | 0.3 ms | 19 | 0.05 ms |
| mkdirat | 1 | 0.22 ms | 223.29 µs | 0.1 ms | 1 | 0.04 ms |
| unlinkat | 2 | 0.19 ms | 97.42 µs | 0.1 ms | 2 | 0.00 ms |
| get_tid | 2 | 0.00 ms | 0.98 µs | 0.1 ms | 0 | 0.00 ms |
| exit_group | 1 | 0.00 ms | 0.00 µs | 0.1 ms | 0 | 0.00 ms |
| openat | 26 | 0.25 ms | 9.61 µs | 0.0 ms | 32 | 0.12 ms |

1. **Where the time goes.**
   - 34 fsyncs at 2.03 ms each (profiled). The window is 88% idle: the time is device waits and handoffs, not CPU.
   - Per fsync: about 15 block reads, 17 writes and 2 flushes; 3,528 context switches for 34 fsyncs.
   - Linux's fsync costs 18 µs of strace-reported time per call and 0.57 ms of row wall.
2. **Mechanism:** S3 (read-back), S4 (whole-generation commit with two flushes) and S2's handoffs.
3. **Design:**
   - D4 adopts the nodes a commit writes into the decoded cache as the next generation's clean copy, and derives the cache budget from RAM instead of the 4 MiB cap.
   - D3 turns an fsync into one log append and one flush, with the tree apply in the background. Durability is unchanged: the log record is on stable storage before fsync returns.
   - Prediction: **4.03x → 3.26x after D4, 1.25x after D3.**

### disk.sequential-write, 3.77x (1.32 s vs 0.35 s) and disk.sequential-read, 1.90x (83 ms vs 44 ms)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 1444 ms, 4 CPUs) | 0.8 ms | 289.2 / 0.5 / 644.3 / 112.6 ms | 4727 ms | 69,116 | zero-fill 537, file 0, COW 20 |
| Linux (bench process tree) | 1.0 ms | 255.5 ms system (perf stat) | - | 222 | 656 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| write | 1,036 | 1162.19 ms | 1121.80 µs | 181.9 ms | 1,026 | 166.65 ms |
| fsync | 16 | 1991.78 ms | 124486.42 µs | 0.2 ms | 3 | 6.27 ms |
| read | 1,129 | 80.18 ms | 71.02 µs | 80.1 ms | 1,124 | 50.14 ms |
| unlinkat | 2 | 19.68 ms | 9838.10 µs | 19.9 ms | 2 | 33.28 ms |
| openat | 46 | 4.73 ms | 102.84 µs | 2.7 ms | 33 | 0.27 ms |
| newfstatat | 18 | 6.16 ms | 342.34 µs | 2.3 ms | 19 | 0.09 ms |
| mkdirat | 2 | 0.82 ms | 410.92 µs | 0.7 ms | 1 | 0.04 ms |
| renameat | 2 | 0.33 ms | 167.33 µs | 0.5 ms | 1 | 0.02 ms |

1. **Where the time goes.**
   - Write: 1,036 `write` calls at 1.12 ms mean (max 299 ms: throttled at the dirty limit), so the writer waits on writeback. Writeback is one kernel thread at 0.644 CPU-s plus 669 ms of device wait in a 1.33 s row: they run in series. Linux's write row is 0.35 s, with 256 ms of system CPU for the whole invocation.
   - Read: 1,129 `read` calls of about 1 MiB, 80 ms of sampled CPU, spent copying. No block reads in the window.
2. **Mechanism:** S5 (bounce frames, per-request frame allocation, 64 KiB runs, 512 KiB in flight), S6 (single-chain CRC) and K-a (word copies) for both rows.
3. **Design:**
   - **W1:** DMA straight from page-cache frames, with the frames pinned while the request is in flight. Scatter-gather descriptors up to the device's segment limit. Runs sized by the device's limits, not 64 KiB. An in-flight budget large enough to keep the queue full.
   - **W2:** CRC-32C over three interleaved streams, combined at the end.
   - **K1:** copies of 64 bytes per iteration with `LDP`/`STP`. Clear PAN for the duration of a copy whose user range is already checked against the user address space, keep the same fault fix-up contract, and use `FEAT_MOPS`'s unprivileged copy when the CPU reports it.
   - Data checksums and fsync ordering stay as they are.
   - Prediction: **sequential-write 3.77x → 1.53x; sequential-read 1.90x → 1.00x** (the copy alone predicts below parity; the model floors at 1.0).

### compile.rustc-vv, 2.76x (9.3 ms vs 3.4 ms) and process.rustc-first-output, 2.75x (7.7 ms vs 2.8 ms)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 16 ms, 4 CPUs) | 7.6 ms | 0.8 / 3.1 / 3.4 / 0.8 ms | 49 ms | 440 | zero-fill 391, file 926, COW 1,392 |
| Linux (bench process tree) | 1.0 ms | 3.5 ms system (perf stat) | - | 9 | 2,338 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| read | 61 | 12.58 ms | 206.21 µs | 0.0 ms | 128 | 0.59 ms |
| fsync | 3 | 6.76 ms | 2253.71 µs | 0.2 ms | 2 | 0.07 ms |
| openat | 33 | 0.22 ms | 6.76 µs | 0.4 ms | 53 | 0.28 ms |
| get_random | 1 | 0.00 ms | 2.29 µs | 0.3 ms | 3 | 0.01 ms |
| newfstatat | 13 | 0.90 ms | 68.88 µs | 0.0 ms | 21 | 0.10 ms |
| exec | 3 | 0.24 ms | 79.25 µs | 0.0 ms | 3 | 0.11 ms |
| renameat | 1 | 0.19 ms | 193.92 µs | 0.0 ms | 1 | 0.01 ms |
| unlinkat | 1 | 0.14 ms | 141.75 µs | 0.0 ms | 1 | 0.03 ms |

1. **Where the time goes.** User CPU is 7.6 ms on Breenix (25 of 29 samples in ld-breenix) against 0.98 ms on Linux. Faults are about 3 ms on Breenix (2,709 faults, 1,392 of them COW from relocation writes) against 2,338 on Linux. The difference between the two rows is exit and teardown: 1.6 ms on Breenix vs 0.6 ms on Linux.
2. **Mechanism:** U4, plus fault cost (K-c).
3. **Design (L1):**
   - Apply the first RELACOUNT entries, which the ELF ABI places first as RELATIVE, in a tight loop that checks bounds once per segment.
   - Cache the segment that the last address fell in.
   - Resolve each symbolic relocation's symbol once per index, using the GNU hash Bloom filter to skip objects that cannot define it.
   - K5 lowers the remaining fault cost.
   - Prediction: **rustc-vv 2.76x → 1.27x; first-output 2.75x → 1.03x.**

### disk.walk, 2.58x (3.3 ms vs 1.3 ms)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 691 ms, 4 CPUs) | 3.6 ms | 646.4 / 1.2 / 69.2 / 9.9 ms | 2029 ms | 8,994 | zero-fill 1,031, file 0, COW 18 |
| Linux (bench process tree) | 4.0 ms | 59.4 ms system (perf stat) | - | 5 | 705 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| unlinkat | 10,107 | 512.92 ms | 50.75 µs | 489.9 ms | 10,107 | 66.17 ms |
| openat | 10,247 | 150.28 ms | 14.67 µs | 138.3 ms | 10,243 | 77.01 ms |
| getdents64 | 428 | 11.13 ms | 25.99 µs | 9.3 ms | 426 | 3.78 ms |
| close | 10,244 | 2.10 ms | 0.20 µs | 3.4 ms | 10,235 | 35.16 ms |
| mkdirat | 114 | 11.03 ms | 96.72 µs | 2.7 ms | 113 | 1.25 ms |
| fsync | 9 | 43.40 ms | 4822.23 µs | 0.2 ms | 2 | 0.07 ms |
| munmap | 312 | 0.57 ms | 1.83 µs | 0.7 ms | 10 | 0.06 ms |
| renameat | 2 | 1.16 ms | 578.19 µs | 0.6 ms | 1 | 0.03 ms |

1. **Where the time goes.** The row is the directory enumeration only (about 100 directories, 10,000 entries). The case's 428 `getdents64` calls average 26 µs. Linux makes 426 calls. The case's syscall table also covers setup and cleanup, which create and remove the tree, so it cannot split the row's share exactly (T-E).
2. **Mechanism:** S7 (a pass per getdents), plus S1 for opening directories.
3. **Design (D6):** serve getdents from a decoded per-directory entry run, built once per directory and invalidated on that directory's edits. No foreground pass per call. Plus D1. Prediction: **2.58x → 1.21x.** Evidence is thin.

### memory.malloc-1t, 2.12x and memory.malloc-4t, 1.94x

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 19 ms, 4 CPUs) | 10.5 ms | 1.5 / 0.0 / 3.8 / 1.0 ms | 56 ms | 439 | zero-fill 26, file 0, COW 18 |
| Linux (bench process tree) | 6.4 ms | 0.0 ms system (perf stat) | - | 5 | 144 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| futex | 3 | 12.56 ms | 4186.40 µs | 0.0 ms | 3 | 1.15 ms |
| unlinkat | 1 | 0.19 ms | 189.50 µs | 0.5 ms | 1 | 0.01 ms |
| close | 24 | 0.01 ms | 0.30 µs | 0.5 ms | 23 | 0.08 ms |
| fsync | 3 | 7.30 ms | 2434.86 µs | 0.0 ms | 2 | 0.03 ms |
| renameat | 1 | 0.25 ms | 252.29 µs | 0.3 ms | 1 | 0.01 ms |
| exit_group | 1 | 0.00 ms | 0.00 µs | 0.3 ms | 0 | 0.00 ms |
| newfstatat | 5 | 0.54 ms | 108.97 µs | 0.0 ms | 19 | 0.07 ms |
| read | 53 | 0.21 ms | 3.88 µs | 0.0 ms | 99 | 0.34 ms |

1. **Where the time goes.** User CPU, in `free` and `allocate`: 11.3 ns per pair vs 5.3 ns on Linux. The 4-thread row is the same per thread. No syscalls or faults in the loop on either side.
2. **Mechanism:** U2.
3. **Design (M2):**
   - Give each raw clone its own allocator state when it is created, so a thread's cache has one owner. The cache guard can then be a plain flag plus a compiler signal fence, not an atomic read-modify-write.
   - Derive the size class of a small block from its arena (page-aligned arena header), not from a per-block header.
   - Prediction: **1t 2.12x → 1.21x; 4t 1.94x → 1.14x.** This needs an instruction count of the fast path before and after (a host check); no boot is needed to settle it.

### compile.yes-dev-box, 2.05x (0.26 s vs 0.13 s)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 279 ms, 4 CPUs) | 249.2 ms | 103.1 / 69.3 / 17.4 / 4.8 ms | 654 ms | 6,837 | zero-fill 50,975, file 9,670, COW 9,299 |
| Linux (bench process tree) | 168.5 ms | 57.3 ms system (perf stat) | - | 353 | 53,966 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| futex | 54,251 | 1022.03 ms | 18.84 µs | 26.2 ms | 1,712 | 367.89 ms |
| read | 1,492 | 523.05 ms | 350.57 µs | 8.2 ms | 3,660 | 24.78 ms |
| munmap | 4,359 | 22.00 ms | 5.05 µs | 19.1 ms | 279 | 4.03 ms |
| clone | 85 | 12.06 ms | 141.84 µs | 11.9 ms | 74 | 2.21 ms |
| mmap | 5,504 | 12.84 ms | 2.33 µs | 11.7 ms | 584 | 3.07 ms |
| mprotect | 1,516 | 5.64 ms | 3.72 µs | 7.2 ms | 254 | 1.47 ms |
| newfstatat | 1,122 | 4.66 ms | 4.16 µs | 4.7 ms | 682 | 2.16 ms |
| openat | 340 | 5.78 ms | 16.99 µs | 3.2 ms | 564 | 2.48 ms |

1. **Where the time goes.**
   - Breenix is busy for 0.46 CPU-s, against Linux's 0.22 task-clock.
   - User: 0.25 vs 0.17 s. About 30 ms of that is ld-breenix.
   - Kernel: 0.19 vs 0.06 s.
   - futex: 54,251 calls vs 1,712. mmap: 5,504 vs 584. munmap: 4,359 vs 279. mprotect: 1,516 vs 254.
   - Fault counts are close: 70,000 on Breenix vs 54,000 on Linux.
2. **Mechanism:** U3, U1 and K-b, U4, K-c, and T1 for the remaining user time.
3. **Design:** T1 (futex economy), L1, M1, K4, K5 and C1. Prediction: **2.05x → 1.42x.** It stays over 1.2x because user CPU in cargo and rustc dominates once the kernel shares shrink.

### compile.hello-object, 1.99x (17.4 ms vs 8.7 ms)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 24 ms, 4 CPUs) | 10.9 ms | 3.3 / 2.7 / 5.5 / 0.8 ms | 72 ms | 597 | zero-fill 1,766, file 1,992, COW 1,393 |
| Linux (bench process tree) | 6.1 ms | 4.1 ms system (perf stat) | - | 22 | 5,804 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| futex | 1,002 | 23.00 ms | 22.96 µs | 0.3 ms | 507 | 18.82 ms |
| read | 67 | 27.11 ms | 404.58 µs | 0.0 ms | 126 | 0.10 ms |
| newfstatat | 60 | 0.45 ms | 7.47 µs | 1.2 ms | 40 | 0.07 ms |
| munmap | 185 | 0.69 ms | 3.75 µs | 0.6 ms | 38 | 0.21 ms |
| openat | 45 | 0.69 ms | 15.34 µs | 0.4 ms | 63 | 0.18 ms |
| fsync | 3 | 8.78 ms | 2927.26 µs | 0.0 ms | 2 | 0.07 ms |
| mmap | 351 | 0.43 ms | 1.22 µs | 0.3 ms | 99 | 0.40 ms |
| unlinkat | 4 | 0.27 ms | 66.42 µs | 0.3 ms | 4 | 0.03 ms |

1. **Where the time goes.** User 11 ms (6.3 ms of it ld-breenix) vs Linux's 6.1 ms. 5.5 ms of BreenFS kernel-thread work (the object write and the wrapper's fsyncs). 1,002 futex calls vs 507. Fault counts are similar (5,151 vs 5,804).
2. **Mechanism:** U4, S2 and S3, U3, K-c.
3. **Design:** L1, D4, D2, T1, K5 and C1. Prediction: **1.99x → 1.22x.**

### compile.bcc 1.97x, bld 1.54x, bmake 1.52x, bobj 1.66x

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 14967 ms, 4 CPUs) | 9325.0 ms | 5081.4 / 572.4 / 106.7 / 89.1 ms | 44678 ms | 43,144 | zero-fill 816,927, file 9,886, COW 9,263 |
| Linux (bench process tree) | 7404.6 ms | 147.7 ms system (perf stat) | - | 153 | 167,175 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| futex | 19,015 | 93425.98 ms | 4913.28 µs | 25.3 ms | 1,494 | 927.07 ms |
| munmap | 67,968 | 2490.50 ms | 36.64 µs | 2497.2 ms | 222 | 2.82 ms |
| mmap | 69,068 | 1812.72 ms | 26.25 µs | 1829.4 ms | 507 | 2.68 ms |
| read | 6,998 | 29869.01 ms | 4268.22 µs | 9.5 ms | 11,183 | 33.68 ms |
| mprotect | 20,972 | 667.65 ms | 31.84 µs | 665.4 ms | 199 | 1.22 ms |
| openat | 422 | 26.53 ms | 62.87 µs | 21.2 ms | 551 | 2.51 ms |
| clone | 33 | 10.90 ms | 330.16 µs | 10.8 ms | 30 | 1.05 ms |
| newfstatat | 1,929 | 9.51 ms | 4.93 µs | 8.3 ms | 951 | 2.22 ms |

1. **Where the time goes** (bcc). These builds run nearly serially, so wall time tracks busy CPU.
   - Busy CPU: 14.55 CPU-s on Breenix (net of the instrument) against 7.55 s on Linux.
   - User: 9.33 vs 7.40 s.
   - mmap, munmap and mprotect: 4.35 CPU-s net. Linux spends 0.15 s of system time on everything.
   - Zero-fill faults: 0.48 s.
   - bld, bmake and bobj have the same shape at smaller scale. Their mapping share is 14%, 14% and 8%, and their user ratios are 1.17x, 1.18x and 1.38x.
2. **Mechanism:** K-b (per-call cost grows with mapping count), U1 (call count and re-zeroing), K-c, U3, and T1 for the user-time gap.
3. **Design:**
   - **K4:** keep the VMAs in an ordered tree keyed by start, and keep running totals for RLIMIT_AS and RLIMIT_DATA, updated on insert, remove, split and protection change. `range_is_mapped`, `covered_bytes` and `unmap_range` then touch only the overlapping VMAs.
   - **M1:**
     - Keep freed large blocks in size-segregated caches with a byte bound and time decay, releasing pages with `MADV_DONTNEED` rather than unmapping.
     - Serve alignments up to the page size from the size-class arenas.
     - Grow realloc in place when the next pages are free, or move it with `mremap`.
   - T1, K5 and M2 as above.
   - **C1:** build the Breenix-hosted compiler with profile-guided optimization from a training run on Breenix, if T-C shows that the user gap follows the compiler build.
   - Predictions: **bcc 1.97x → 1.14x, bld 1.54x → 1.09x, bmake 1.52x → 1.07x, bobj 1.66x → 1.21x.**
   - Without C1, the model leaves them at 1.33x, 1.26x, 1.24x and 1.39x (and yes-dev-box at 1.55x, hello-object at 1.28x). The 35-row geomean is then 1.099x instead of 1.077x.

### network.tcp-host-to-guest, 1.44x (693 MB/s vs 996 MB/s)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 61 ms, 4 CPUs) | 1.0 ms | 44.7 / 0.0 / 6.3 / 50.6 ms | 167 ms | 1,038 | zero-fill 57, file 0, COW 18 |
| Linux (bench process tree) | 0.5 ms | 5.1 ms system (perf stat) | - | 519 | 148 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| recv_from | 19,204 | 47.31 ms | 2.46 µs | 43.9 ms | 516 | 6.04 ms |
| fsync | 3 | 34.35 ms | 11449.39 µs | 0.0 ms | 2 | 0.05 ms |
| write | 3 | 0.05 ms | 16.69 µs | 0.5 ms | 2 | 0.03 ms |
| unlinkat | 1 | 0.05 ms | 45.29 µs | 0.2 ms | 1 | 0.03 ms |
| newfstatat | 5 | 0.30 ms | 60.21 µs | 0.0 ms | 19 | 0.10 ms |
| mkdirat | 1 | 0.23 ms | 228.96 µs | 0.0 ms | 1 | 0.04 ms |
| connect | 1 | 0.22 ms | 220.21 µs | 0.0 ms | 1 | 0.04 ms |
| renameat | 1 | 0.20 ms | 201.00 µs | 0.0 ms | 1 | 0.01 ms |

1. **Where the time goes.** 19,204 `recv_from` calls at 2.46 µs vs Linux's 516. Interrupts take 21% of the window's CPU. The receiver is not CPU-bound (69% idle), so the cost is wake latency per small read.
2. **Mechanism:** K-e.
3. **Design (N1, the old F14):** wake the reader once per receive batch (after the NAPI poll that queued data), not per segment. Deliver everything queued in order up to the caller's length. Enlarge the RX ring and its poll budget. K1 speeds the copy. Prediction: **1.44x → 1.02x.**

### memory.anonymous-touch, 1.35x (45 ms vs 34 ms)

| side | user CPU | kernel CPU (syscalls / faults / kernel threads / IRQ) | idle | context switches | page faults |
|---|---:|---|---:|---:|---|
| Breenix (case window 59 ms, 4 CPUs) | 1.4 ms | 4.5 / 44.1 / 6.4 / 1.2 ms | 178 ms | 603 | zero-fill 65,559, file 0, COW 18 |
| Linux (bench process tree) | 5.0 ms | 31.6 ms system (perf stat) | - | 5 | 65,675 minor |

| syscall | Breenix calls | Breenix entry-to-exit total | Breenix mean | Breenix sampled CPU | Linux calls | Linux strace -c seconds |
|---|---:|---:|---:|---:|---:|---:|
| munmap | 1 | 3.74 ms | 3736.00 µs | 3.6 ms | 9 | 6.29 ms |
| openat | 26 | 0.20 ms | 7.51 µs | 0.5 ms | 31 | 0.16 ms |
| fsync | 3 | 8.70 ms | 2900.94 µs | 0.0 ms | 2 | 0.07 ms |
| newfstatat | 5 | 0.34 ms | 67.97 µs | 0.2 ms | 19 | 0.07 ms |
| mkdirat | 1 | 0.17 ms | 169.17 µs | 0.2 ms | 1 | 0.00 ms |
| read | 53 | 0.17 ms | 3.19 µs | 0.0 ms | 99 | 0.45 ms |
| unlinkat | 1 | 0.16 ms | 157.79 µs | 0.0 ms | 1 | 0.03 ms |
| renameat | 1 | 0.15 ms | 148.00 µs | 0.0 ms | 1 | 0.02 ms |

1. **Where the time goes.** 65,559 zero-fill faults at 0.574 µs (37.6 ms) vs Linux's 65,673 faults in about 31.6 ms of system time.
2. **Mechanism:** K-c.
3. **Design (K5):**
   - Fault-ahead for anonymous memory: when a fault lands right after the previous one in the same VMA, map the next few zeroed pages too, bounded by the VMA and by a small window that doubles on each sequential hit.
   - Keep a pool of pre-zeroed frames, refilled by an idle-priority thread.
   - Sparse access patterns keep one page per fault.
   - Prediction: **1.35x → 1.00x.**

### network.scp-upload, 2.06x (146 ms vs 71 ms) and network.scp-download, 1.68x (167 ms vs 99 ms)

No Breenix profile (see the row's section).

Linux sftp-server child: user 0.0 ms, system 9.0 ms, 112 context switches, 1,538 minor faults.

| syscall (Linux) | calls | strace -c seconds |
|---|---:|---:|
| ppoll | 511 | 4.03 ms |
| read | 500 | 4.35 ms |
| write | 68 | 2.32 ms |
| lseek | 32 | 0.23 ms |
| mmap | 22 | 0.08 ms |

1. **Where the time goes.** No Breenix profile exists (section 2).
   - The unprofiled pair shows 8 MB at 55 MB/s up and 48 MB/s down. Raw TCP on the same VM runs at 693 and 382 MB/s, and `ssh.round-trip` is 0.31x, so neither the network path nor session setup explains it.
   - Linux's sftp-server child uses 9 ms of system CPU and 500 reads for the upload.
2. **Mechanism:** unattributed. Leads:
   - N1 (scalar ChaCha20 in bsshd);
   - K-e on upload's receive side;
   - S5 and K-a for the file write and read;
   - bsshd's channel window and packet sizes (`libs/libbreenix/src/ssh/channel.rs:15-18`).
3. **Design:** T-F first. Then N1 (receive), N2 (four-block NEON ChaCha20 and 64-bit-limb Poly1305; NEON is part of the ARMv8-A base architecture) and W1. Prediction: **upload 2.06x → 1.73x, download 1.68x → 1.49x.** 65–75% of these rows is unattributed and carries no prediction.

## 7. Ranked fix list

Ranked by drop in the 35-row geometric mean per hour of work, each step evaluated after the fixes above it. "Drop per hour" is the unweighted figure. Hours cover:

- the change;
- its check-first host tests;
- one acceptance boot of what it reaches;
- its ARM64 before/after pair.

The geomean now is 1.686x.

| Rank | Fix | Lane | Rows it moves (ratio before → after, in plan order) | Size | Risk | Depends on | Geomean after | Drop per hour |
|---:|---|:---:|---|---|---|---|---:|---:|
| 1 | **D1** Name and attribute cache sized to RAM, kept across commit installs | S | `disk.stat` 12.64→1.24; `disk.unlink` 9.96→8.27; `disk.create` 8.15→7.11; `disk.walk` 2.58→2.13 | 2 PR, 12 h | medium (stale-answer paths) | - | 1.555 | 0.674% |
| 2 | **L1** ld-breenix: RELACOUNT fast loop, per-object segment cache, cached symbolic binds | P | `process.rustc-first-output` 2.75→1.22; `compile.rustc-vv` 2.76→1.54; `compile.hello-object` 1.99→1.61; `compile.yes-dev-box` 2.05→1.95; `compile.bobj` 1.66→1.59; `compile.bld` 1.54→1.53; `compile.bmake` 1.52→1.51; `compile.bcc` 1.97→1.97 | 2 PR, 10 h | low-medium | - | 1.481 | 0.487% |
| 3 | **K1** Wide kernel/user copies (LDP/STP under a PAN window, FEAT_MOPS when present) | P | `disk.sequential-read` 1.90→1.00; `disk.sequential-write` 3.77→3.58; `disk.create` 7.11→6.99; `network.tcp-host-to-guest` 1.44→1.40; `network.scp-download` 1.68→1.64 | 1 PR, 6 h | medium (uaccess fault fix-ups) | - | 1.449 | 0.360% |
| 4 | **M2** malloc fast path: no atomic RMW per call, headerless small classes | P | `memory.malloc-1t` 2.12→1.21; `memory.malloc-4t` 1.94→1.14; `compile.yes-dev-box` 1.95→1.91; `compile.bld` 1.53→1.51; `compile.bmake` 1.51→1.49; `compile.bcc` 1.97→1.95; `compile.bobj` 1.59→1.58 | 1 PR, 12 h | medium (fork and signal reentry) | - | 1.402 | 0.274% |
| 5 | **K5** Fault path: anonymous fault-ahead and idle pre-zeroed frames | P | `memory.anonymous-touch` 1.35→1.00; `compile.rustc-vv` 1.54→1.27; `process.rustc-first-output` 1.22→1.03; `compile.yes-dev-box` 1.91→1.82; `compile.hello-object` 1.61→1.54; `compile.bobj` 1.58→1.55; `compile.bcc` 1.95→1.93; `compile.bld` 1.51→1.49; `compile.bmake` 1.49→1.47 | 2 PR, 12 h | medium-high (fault path) | - | 1.370 | 0.194% |
| 6 | **W1** virtio-blk writeback: DMA from cache frames, larger runs, deeper window | S | `disk.sequential-write` 3.58→1.73; `disk.fsync` 4.03→3.87; `network.scp-upload` 2.06→1.99 | 2 PR, 16 h | medium (DMA lifetime of cache frames) | - | 1.339 | 0.142% |
| 7 | **K4** VMA index: ordered tree plus running AS/DATA totals for mmap, munmap, mprotect | P | `compile.bcc` 1.93→1.40; `memory.driver-mmap` 6.37→5.99; `compile.bmake` 1.47→1.28; `compile.bld` 1.49→1.31; `compile.bobj` 1.55→1.46; `compile.yes-dev-box` 1.82→1.79 | 2 PR, 16 h | medium (the mapping paths) | - | 1.312 | 0.130% |
| 8 | **D4** BreenFS: adopt committed nodes into the decoded cache; budget from RAM | S | `disk.fsync` 3.87→3.11; `disk.unlink` 8.27→8.09; `disk.create` 6.99→6.84; `compile.hello-object` 1.54→1.49 | 1 PR, 8 h | medium (cache coherence across generations) | - | 1.301 | 0.105% |
| 9 | **D2** BreenFS foreground edits on decoded nodes, no replay copy, no commit-lock waits (F11) | S | `disk.unlink` 8.09→3.39; `disk.create` 6.84→3.26; `disk.fsync` 3.11→2.84; `compile.hello-object` 1.49→1.37 | 3 PR, 30 h | high (metadata engine) | D4 | 1.236 | 0.170% |
| 10 | **D6** readdir from a decoded per-directory entry run, no pass per getdents | S | `disk.walk` 2.13→1.21 | 1 PR, 8 h | medium | T-E (ranked at half weight: rests on T-E) | 1.216 | 0.203% |
| 11 | **D3** Metadata intent log with batched tree apply (F12 widened; on-disk format v2) | S | `disk.unlink` 3.39→1.74; `disk.fsync` 2.84→1.25; `disk.create` 3.26→1.75 | 5 PR, 60 h | high (format change; coordinator decision) | D2 | 1.145 | 0.101% |
| 12 | **W2** CRC-32C over three interleaved streams | S | `disk.sequential-write` 1.73→1.53 | 1 PR, 4 h | low | - | 1.141 | 0.089% |
| 13 | **N1** TCP receive: one wake per batch, drain the queued bytes, larger RX ring (F14) | P | `network.tcp-host-to-guest` 1.40→1.02; `network.scp-upload` 1.99→1.91 | 2 PR, 12 h | medium | - | 1.129 | 0.086% |
| 14 | **K2** User-mode clock reads (vDSO-style data page) and a lean mmap path | P | `memory.driver-mmap` 5.99→4.22 | 2 PR, 10 h | medium (new user ABI page) | T-D (ranked at half weight: rests on T-D) | 1.118 | 0.100% |
| 15 | **T1** Futex economy: condvar wakes only with waiters, bounded spin, std on futex | P | `compile.yes-dev-box` 1.79→1.67; `compile.hello-object` 1.37→1.28; `compile.bobj` 1.46→1.43; `compile.bld` 1.31→1.30; `compile.bmake` 1.28→1.27; `compile.bcc` 1.40→1.39 | 2 PR, 10 h | medium (sync primitives; std needs a toolchain restage) | - | 1.112 | 0.050% |
| 16 | **N2** bsshd ChaCha20 four-block NEON and 64-bit-limb Poly1305 | P | `network.scp-upload` 1.91→1.73; `network.scp-download` 1.64→1.49 | 1 PR, 8 h | low-medium | T-F (ranked at half weight: rests on T-F) | 1.106 | 0.071% |
| 17 | **C1** Build the Breenix-hosted rustc with profile-guided optimization | P | `compile.bcc` 1.39→1.21; `compile.bobj` 1.43→1.26; `compile.bld` 1.30→1.12; `compile.bmake` 1.27→1.10; `compile.yes-dev-box` 1.67→1.54; `compile.hello-object` 1.28→1.22 | 2 PR, 30 h | medium (toolchain build pipeline) | T-C (ranked at half weight: rests on T-C) | 1.084 | 0.066% |
| 18 | **M1** libc keeps freed large and over-aligned blocks; realloc grows in place | P | `compile.yes-dev-box` 1.54→1.42; `compile.bcc` 1.21→1.14; `compile.bobj` 1.26→1.21; `compile.bmake` 1.10→1.07; `compile.bld` 1.12→1.09 | 2 PR, 12 h | medium (suite memory readings) | T-A (ranked at half weight: rests on T-A) | 1.077 | 0.054% |

### Two lanes that share no subsystem

- **Lane P (processes and memory: kernel memory, copies and network; libc, loader, std, toolchain, bsshd)**, 138 h in rank order: L1 (10 h) → K1 (6 h) → M2 (12 h) → K5 (12 h) → K4 (16 h) → N1 (12 h) → K2 (10 h) → T1 (10 h) → N2 (8 h) → C1 (30 h) → M1 (12 h).
- **Lane S (storage: BreenFS, block cache, virtio-blk)**, 138 h in rank order: D1 (12 h) → W1 (16 h) → D4 (8 h) → D2 (30 h) → D6 (8 h) → D3 (60 h) → W2 (4 h).

- **Lane P** touches:
  - kernel memory management: `memory/`, `process/limits.rs`, `syscall/mmap.rs`;
  - the uaccess routines: `syscall/userptr.rs`;
  - the time page and the socket/TCP receive path;
  - libc, ld-breenix, the Rust fork's `sys/sync` selection, bsshd's crypto and the toolchain build.
- **Lane S** touches `fs/breenfs/`, `fs/vfs/path_cache.rs`, `block/` and `drivers/virtio/block_mmio.rs`.
- The lanes meet at one point. K1 and W1 both speed `sequential-write`, through different code, so their before/after pairs must not overlap.
- Within Lane P, the std half of T1, and C1, need a toolchain restage before they reach the compile rows. The libc and ld-breenix halves reach them through the shipped `libc.so` (F1) and the loader.
- The six measurements (section 9) go first in the lane that needs them. Each is a single targeted profile or host check.

### Predicted ratio of each row over 1.2x after the whole list

| Row | Now | After the list | Under 1.2x | Fixes that move it |
|---|---:|---:|:---:|---|
| `disk.stat` | 12.64x | 1.24x | **no** | D1 |
| `disk.unlink` | 9.96x | 1.74x | **no** | D1, D4, D2, D3 |
| `disk.create` | 8.15x | 1.75x | **no** | D1, K1, D4, D2, D3 |
| `memory.driver-mmap` | 6.37x | 4.22x | **no** | K4, K2 |
| `disk.fsync` | 4.03x | 1.25x | **no** | W1, D4, D2, D3 |
| `disk.sequential-write` | 3.77x | 1.53x | **no** | K1, W1, W2 |
| `compile.rustc-vv` | 2.76x | 1.27x | **no** | L1, K5 |
| `process.rustc-first-output` | 2.75x | 1.03x | yes | L1, K5 |
| `disk.walk` | 2.58x | 1.21x | **no** | D1, D6 |
| `memory.malloc-1t` | 2.12x | 1.21x | **no** | M2 |
| `network.scp-upload` | 2.06x | 1.73x | **no** | W1, N1, N2 |
| `compile.yes-dev-box` | 2.05x | 1.42x | **no** | L1, M2, K5, K4, T1, C1, M1 |
| `compile.hello-object` | 1.99x | 1.22x | **no** | L1, K5, D4, D2, T1, C1 |
| `compile.bcc` | 1.97x | 1.14x | yes | L1, M2, K5, K4, T1, C1, M1 |
| `memory.malloc-4t` | 1.94x | 1.14x | yes | M2 |
| `disk.sequential-read` | 1.90x | 1.00x | yes | K1 |
| `network.scp-download` | 1.68x | 1.49x | **no** | K1, N2 |
| `compile.bobj` | 1.66x | 1.21x | **no** | L1, M2, K5, K4, T1, C1, M1 |
| `compile.bld` | 1.54x | 1.09x | yes | L1, M2, K5, K4, T1, C1, M1 |
| `compile.bmake` | 1.52x | 1.07x | yes | L1, M2, K5, K4, T1, C1, M1 |
| `network.tcp-host-to-guest` | 1.44x | 1.02x | yes | K1, N1 |
| `memory.anonymous-touch` | 1.35x | 1.00x | yes | K5 |

## 8. Rows the plan cannot bring under 1.2x, and why

Clearly over after the whole list:

- **`disk.unlink` (1.74x) and `disk.create` (1.75x).** Even with D3, the model keeps several microseconds per operation of node and allocator work that it cannot remove on evidence. Reaching 1.2x needs about 3.3 µs per unlink and 5 µs per create, all-in. I can name no design in this tree that has been shown to reach that. D3 is also an on-disk format change that needs the coordinator's decision.
- **`memory.driver-mmap` (4.22x).** About 4 µs of the 7.2 µs row lies outside the syscalls the instrument accounts. No fix can be aimed at it until T-D says where it goes.
- **`disk.sequential-write` (1.53x).**
  - After W1, W2 and K1, the row is bounded by the device's service time.
  - The Linux half has ranged from 0.35 to 0.58 s across the last six pairs, so the ratio this plan is judged against is unstable.
  - Against the six-pair Linux median (about 0.37 s), the predicted ratio is about 1.45x.
- **`network.scp-upload` (1.73x) and `network.scp-download` (1.49x).** Unprofiled. Most of each row is unattributed.
- **`compile.yes-dev-box` (1.42x).** Once the kernel shares shrink, user CPU in cargo and rustc dominates. Its 1.5x user ratio is larger than C1's predicted gain.

Inside the model's error (1.21x to 1.27x), so not promised: `disk.stat` 1.24x, `disk.fsync` 1.25x (needs D3), `compile.rustc-vv` 1.27x, `compile.hello-object` 1.22x, `disk.walk` 1.21x, `memory.malloc-1t` 1.21x and `compile.bobj` 1.21x.

## 9. Thin evidence, and the one measurement that settles each point

- **T-A (decides M1's size).** Who issues bcc's 69,068 mmaps, 67,968 munmaps and 20,972 mprotects? Measure: one profiled bcc with the profiler recording, per mapping syscall, its length, flags and the two user return addresses above the libc wrapper, symbolized on the Mac. A dominant libc `malloc`/`posix_memalign` caller confirms M1. A different library (for example a stack-growth helper) moves the fix there.
- **T-B (confirms D1's hit rate).** Path-cache hit, miss and whole-view invalidation counters over one small-files profile. A hit rate above 95% after D1 is the prediction.
- **T-C (decides C1).** Is the compile rows' user gap the compiler build or Breenix?
  - Measure on the Linux reference guest, black box: time bcc with the distributed nightly against a Linux-hosted build of our fork at a763a7dd7 with the ak5 build configuration.
  - If ours is about 1.2x slower in user time on Linux too, the gap is the build, and C1 closes it. If they match, the gap is on Breenix, and the next profile looks at TLB and cache behaviour.
- **T-D (explains driver-mmap).** Record CNTVCT at the bbench thread's exception entry and return and at the two clock reads around `map_ns`, in a per-thread event ring, for one file-map run. Settles where the 4 unaccounted µs go.
- **T-E (splits compound rows).** bbench marks each row's start and end so the profiler can bracket its syscall and fault tables per row. One profile of small-files, walk and sequential then attributes create, stat, unlink, walk, write and read exactly. Today they share a case window with setup and cleanup.
- **T-F (makes the scp rows attributable).** A profile-mode path that holds a capture open around a host-driven transfer. Then one profile of each scp direction.
- **T-G (stabilizes the bar).** The Linux half of `sequential-write` and `scp-upload` varies by up to 1.9x between pairs. Take ten Linux samples per row in phase 3's baseline pair, and report those rows' ratios against that median.

Also thin:

- The shares in section 6 for `disk.walk`, `compile.hello-object` and the scp rows. T-E and T-F settle them.
- `TcpSock::recv_user`'s 49.6% self time, which is unexplained by its body. It may be the inlined `wait_until` spinning. N1's acceptance pair will show it.

## 10. Order of work proposed to the coordinator

1. Start the two lanes at once:
   - Lane S with D1, which ranks first and stands on code facts alone.
   - Lane P with L1, then K1 and M2.
2. Run T-A, T-C and T-E early. They cost one profile or host check each and decide M1, C1, D6 and the walk prediction.
3. Bring D3 (format v2) to the coordinator when D2 has landed and its pair is in. It is the only path in this plan that takes `disk.fsync` near 1.2x and `disk.unlink` and `disk.create` below 2x.
4. Each fix carries:
   - its rows and predicted ratios from section 7;
   - its check-first host tests;
   - one acceptance boot;
   - the DEV-101(3) boot gate;
   - its ARM64 before/after pair.

   A fix that misses its prediction is re-attributed before the next one starts (DEV-121(4)).

## 11. L1 as built (lane P, December 1)

Decisions and deviations from the L1 design in section 6, each with its reason (DEV-39(2), DEV-160(5)).

- **Where the time went, measured first.** On the Mac, the loader core relocating the staged load set (rustc, librustc_driver, libc.so, scope order as the interpreter builds it) took 3.5 ms for librustc_driver. 1.1 ms of it was the 281,474 RELATIVE records and 2.4 ms the 16,148 symbolic ones. The names those records look up average 135 bytes. 13,518 of the 16,154 symbolic records name distinct indices; only 323 of librustc_driver's 20,126 dynamic symbols are undefined, so most lookups end in librustc_driver itself after rustc's empty Bloom filter rejects them.
- **RELACOUNT is a checked hint.** The RELACOUNT pass verifies that each counted record is RELATIVE against the null symbol, and hands the first record that is not to the generic path. A count past the RELATIVE records, or past the table, therefore behaves as the generic path does. The design's "checks bounds once per segment" becomes one search of the PT_LOADs per change of writable segment plus a two-compare test of each target against the cached segment. A target can lie anywhere, so skipping the per-record test would accept a target outside the object's writable loads.
- **The segment cache serves the generic path too**, not only the RELACOUNT pass. It is kept per object for one relocation call and is filled by `Image::load_span`, the same search `Image::address` makes.
- **The per-index cache is bounded.** It holds S for 256 symbol indices, direct-mapped by index, per object for one relocation call. Reason: the loader core is `no_std` with no allocator, and an exact table needs one word per dynamic symbol (20,126 for librustc_driver). Replaying librustc_driver's relocation order, 256 slots catch 2,315 of the 2,631 repeats an exact table would catch. The cache stores S, and each record adds its own addend.
- **dlopen keeps the 4 KiB per-index table in its registry, not on its stack** (review of PR #3451). Reason: `runtime::dl::open` reserves its whole frame before it reads the name, so the table took the ARM64 frame from 98,256 to 102,176 bytes, past what a 100 KiB pthread stack with 2 KiB in use has left, even for `dlopen(NULL)`. Startup relocation still builds the table on the initial stack. `relocate_with_module` takes the caller's table and clears it first, and `dlopen(NULL)` returns the global handle before entering a separate, never-inlined load frame. Measured prologues: the entry reserves 32 bytes (ARM64) and 24 (x86-64), and entry plus load 98,224 and 97,984, against 98,256 and 98,056 at origin/main. `Object::from_image`, which the load path calls for each new object, is 64 bytes larger because `Object` gained the RELACOUNT field.
- **The Bloom filter was already first.** `SymbolHash::find` has tested the GNU Bloom words before the buckets since F8. L1 keeps that order and adds checks that a Bloom hit on an object without the name (a colliding name, "Ez" and "FY") does not hide the object that defines it.
- **Added beyond the design: name hashing and the NUL search.** With the records' own costs gone, hashing 135-byte names one byte per dependent step and finding their NUL byte by byte were the largest symbolic costs. The GNU hash now folds eight bytes per dependent step (exactly the same function, modulo 2^32), and the NUL search uses core's word-at-a-time search. A single pass that found the NUL and hashed together measured no faster, because the first touch of each name dominates, so it was dropped.
- **Result on the Mac, loader core only:** 3.68 ms before and 1.71 ms after for the whole load set, best of 40 relocations per run, five alternating runs per side. The patch streams for the load set (298,802 stores) are identical except the six TLSDESC resolver words, which hold the test binary's own function address.
- **What L1 does not reach.** The relocation writes still copy-on-write fault 1,392 pages in `rustc -vV`, and the RELA tables are still read through file faults. Both are kernel time, for K5.

## 12. K1 as built (lane P, December 2)

Decisions and deviations from the K1 design in section 6, each with its reason (DEV-39(2), DEV-168(2)).

- **The user side stays unprivileged; there is no PAN window.** The design copies with `LDP`/`STP` on both sides and clears PAN for a copy whose user range passed `is_valid_user_range`. That check does not make a privileged access safe here. A PROT_NONE page is mapped valid with `USER_ACCESSIBLE` removed (`memory/anon_map.rs:181-185`), which on ARM64 is AP=0b10: readable at EL1, not at EL0. PAN faults only privileged accesses to pages EL0 *can* reach (Arm ARM, PSTATE.PAN), so a privileged copy would read a PROT_NONE guard page where `LDTR` returns EFAULT, PAN set or not. K1 therefore keeps the user side unprivileged, as the word routine's accesses already were. Each 64-byte iteration is eight unprivileged words (`LDTR`/`STTR`, which have no pair form) on the user side and four pairs (`LDP`/`STP`) on the kernel side. Before the first block, one unprivileged word copies up to the next 8-byte user boundary (the first block copies its extra bytes again), so no user word crosses a page; within 8 bytes of a page edge a byte head does this instead. The host check pins the instruction count at 1,227 (read) and 1,244 (write) per 4 KiB at unaligned pointers, against 3,145 at origin/main.
- **The last 0..63 bytes are one block ending at the copy's end** when that block lies within one page; it overlaps bytes already copied with the same values. Otherwise the word routine finishes. The first build (f688d4e05) aligned the user pointer one byte at a time and left the tail to the word routine, so a misaligned 64..128-byte copy took more instructions than origin/main's word loop: 125 against 73 for a 64-byte read with the user pointer 1 byte past alignment, 147 against 127 for a 100-byte read at user offset 3 and kernel offset 5. A host measurement of 64..1024-byte copies at user offsets 0, 1, 3, 7 and kernel offsets 0, 1, 5 found that regression; with the word head and the overlapping last block, the new routine costs no more than origin/main's in any of those cases (54 and 72 for the two copies above). A host check now bounds the 100-byte copy at 96 instructions, which origin/main (127) and f688d4e05 (147) both exceed.
- **No copy instruction touches PAN.** Breenix runs with PSTATE.PAN clear: `boot.S` clears it and sets SCTLR_EL1.SPAN. Each exit of the copy routines, a fault's included, therefore leaves PAN as the caller had it, and the check-first test asserts that no copy instruction names PAN. Turning PAN on kernel-wide would change the contract for each kernel path that touches a user address. It would also need PAN saved across a voluntary context switch, so it is left out of K1. Separately, PROT_NONE pages would have to become invalid PTEs before any privileged user copy could be safe.
- **FEAT_MOPS uses the forms whose user side is unprivileged:** `CPYFPRT`/`CPYFMRT`/`CPYFERT` to read and `CPYFPWT`/`CPYFMWT`/`CPYFEWT` to write. They are forward-only, which is correct because the kernel buffer (TTBR1) and the user buffer (TTBR0) lie in disjoint halves of the address space. Each CPU reports ID_AA64ISAR2_EL1.MOPS as it comes online (`user_cpu::init`). The copies use MOPS for 64 bytes or more once the boot CPU has reported it, until a CPU that lacks it comes online. A CPU without it turns MOPS off for good, and a copy already in flight that moves to such a CPU resumes as below.
- **A MOPS fault, Memory Copy exception (EC 0x27) or undefined-instruction exception resumes the word routine** from the progress the CPY registers record. Option A's main and epilogue hold minus the bytes left in Xn, with the end addresses in Xd and Xs. Option B, and a prologue fault in either option, hold the bytes left and the next addresses (Arm A64 ISA, CPYFP* and `UpdateCpyRegisters`). The word routine then finishes the copy or stops at its exact first inaccessible byte, so the fault contract does not rest on the CPY instructions' fault granularity. EC 0x27 is the exception a copy raises after moving to a CPU that uses the other algorithm.
- **A fault inside a 64-byte block resumes the word routine at the end of what the copy has already written** (review round 1 of #3465). The first version resumed at the block's start. The head word, the overlapping last block and a block that crosses a page each revisit bytes already copied, so when another thread revoked the buffer between the fault and the retry, the retry faulted earlier and the copy reported fewer bytes than it had written. Register x16 now holds the user address up to which the destination holds the copy (the copy's start, the head word's end, or the point the last block overlaps from). A read block's fault resumes at the later of x16 and the block's start, since the block's loaded words have not been stored to the kernel buffer yet. Each store word of a write block has its own label, and a fault on word k enters entry k of a two-instruction table that resumes at the later of x16 and the end of words 0..k-1. A last block that would cross a page enters the same fix-ups instead of the word routine directly. A fault on the head word resumes the byte head with the same registers; the faulting word stored no byte. The host check that revokes the buffer after each injected fault (150,720 cases) fails at 60ddf54ad and passes at origin/main and here. With the fix-up, the cost checks read 1,236 (read) and 1,256 (write) instructions per 4 KiB and 76 per 100 bytes.
- **Breenix's EL2 handoffs enable FEAT_MOPS at EL1** (review round 1). The design names only the ID field. When EL2 is enabled, EL1 may execute CPY* only if HCRX_EL2.MSCEn is 1, and a Memory Copy exception from EL1 stays at EL1 only if HCRX_EL2.MCE2 is 0 (Arm ARM, HCRX_EL2). Both of `boot.S`'s handoffs (`drop_to_el1`, `secondary_drop_to_el1`) now write HCRX_EL2 with MSCEn set and MCE2 clear when ID_AA64MMFR1_EL1.HCX reports FEAT_HCX. `tests/arm64_el2_handoff_test.py` runs each block, lifted unchanged, on QEMU's `virt,virtualization=on -cpu max` and copies with CPYFP/CPYFM/CPYFE at EL1: before the change EL1 took an undefined-instruction exception (class 0x0) after both handoffs. When a hypervisor owns EL2 (QEMU without virtualization, HVF, Parallels, VMware), HCRX_EL2 is its to set; a hypervisor that reports FEAT_MOPS but leaves MSCEn clear still gets correct copies, because the undefined-instruction exception resumes the word routine.
- **The handoffs write HCRX_EL2 only where EL3 is not implemented** (review round 2). Firmware at EL3 that leaves SCR_EL3.HXEn clear traps an EL2 access to HCRX_EL2 to EL3 (Arm ARM, SCR_EL3.HXEn), and EL2 can neither read HXEn nor catch the trap, so each handoff now skips the write when ID_AA64PFR0_EL1.EL3 is nonzero. On such a system HCRX_EL2 stays as firmware left it, and if EL1's CPY* are undefined there, each wide copy takes one undefined-instruction exception and finishes in the word routine: correct, and slower than not choosing MOPS. Choosing MOPS there needs a way to learn that firmware enabled HCRX_EL2, which no register visible to EL2 or EL1 gives; Breenix's current targets are not affected (ARM64 QEMU's `virt` has no EL3 without `secure=on`, and Parallels and VMware enter at EL1). `tests/arm64_el2_handoff_test.py` runs both blocks from EL3 on `virt,secure=on` with HXEn clear: before the change each trapped to EL3 with class 0x18. The handoffs write HCRX_EL2 as a whole value rather than updating inherited bits, as they do HCR_EL2: they take EL2 over, the one inherited bit the review names (FnXS) only strengthens nXS-qualified TLBI and DSB, which the kernel does not issue, and inherited bits such as TALLINT would trap to an EL2 whose VBAR_EL2 `boot.S` does not set.
- **Where FEAT_MOPS is tested.** This Mac's CPU (and so the HVF rig guest) does not report FEAT_MOPS, so the rig runs the word path. The MOPS path is checked by the same host harness under QEMU's user-mode `-cpu max` in an arm64 container: the 131 lengths 0 to 130 at 16 user and 16 kernel alignments (134,144 copies), 1,608 real guard-page faults, and 24 resumptions from both algorithms' register forms.

### K1's matched pair (December 2, ARM64 QEMU rig)

The pair of record ran 3:23 to 3:43 AM ET: `k1widecopy-before-20261202-r3` at origin/main 71732f370 and `k1widecopy-after-20261202-r3` at 098ec8fe9 (origin/main merged in), each half with its own Linux run. Two earlier pairs against 51377924e (at f688d4e05 and at 9b0e18ccd) are kept for pooling. A miss is a ratio drop of less than half the predicted drop in log terms (DEV-168(2)).

| Row | Ratio before | Predicted | Ratio after | Breenix before → after | Verdict |
|---|---:|---:|---:|---:|---|
| disk.sequential-read | 2.54 | 1.90 → 1.00 | 1.83 | 106.3 → 77.0 ms | hit (log drop 0.33, half the predicted 0.32) |
| disk.sequential-write | 3.59 | 3.77 → 3.58 | 3.07 | 1.253 → 1.267 s | hit on the ratio; Breenix is flat and the paired Linux run moved 0.349 → 0.412 s |
| disk.create | 7.34 | 7.11 → 6.99 | 7.50 | 299.5 → 305.0 ms | miss |
| network.tcp-host-to-guest | 1.51 | 1.44 → 1.40 | 1.62 | 660.8 → 603.0 MB/s | miss |
| network.scp-download | 1.68 | 1.68 → 1.64 | 1.72 | 166.4 → 167.2 ms | miss |

Where the missed rows' time goes, from `scripts/bench-qemu-arm64.sh profile --run k1widecopy-miss-20261202 --warmup` at 098ec8fe9:

- **disk.create** is openat (10,135 calls, 23.5 µs mean, 171 sampled CPU-ms) and, in the same case, unlinkat (244 CPU-ms): BreenFS B-tree edits (`rebalance`, `pack`, `search`), the kernel allocator and `breenix_kmem_memcpy` (10.2% of kernel samples). Its user copies are path names and small payloads below 64 bytes, which stay on the word routine; the only user-copy symbol among the top 40 kernel functions is that routine's byte loop at 0.6%. The prediction assumed create's user copies were wide.
- **network.tcp-host-to-guest** is 19,062 recv_from calls of about 1.7 KB at 2.4 µs each. `TcpSock::recv_user`'s own code (the inlined receive reservation and lease) takes 47.5% of kernel samples, `breenix_kmem_memcpy` 12.2%, and IRQ handling 21.9% of the window's CPU time. The K1 copy blocks take 5 of 221 kernel samples (2.3%), so a change in their cost cannot move the row by more than a few percent. Breenix's own median across the three pairs moved -7.4%, +9.6% and -8.7%; the pooled ratio is 1.64 → 1.62. The pair of record's -8.7% crosses DEV-82(2)'s 3% bar. The code does not attribute it to K1: K1's only code on recv_from's path is `write_user_prefix`'s copy, the profile shows that copy ran the word path's store block (`breenix_uaccess_store_block`, with no MOPS or exception-handler symbols), and the host cost check counts that path at 1,256 instructions per 4 KiB against origin/main's 3,145, so K1 removes work from the path rather than adding it.
- **network.scp-download** is the composite network case, which the profiler does not run. Its guest-to-host transfer uses the send path, and in the `tcp-send` profile freeing packet fragments (`drop_in_place<Fragments>`) takes 90.4% of kernel samples, with no user-copy symbol among them.

Rows over 3% worse in the pair of record, each against its own Linux run, and why each is not a K1 regression:

- Rows K1 does not reach (DEV-114(1)): memory.anonymous-touch, memory.driver-mmap, memory.driver-touch, memory.driver-map-touch and memory.malloc-4t. Their faults are EL0 faults, and the fault handler consults the copy fixup tables only for EL1 faults (`exception.rs` checks `!el0` and `from_el0` first). disk.fsync times only `sync_all`; its 4 KiB write lies outside the timed region. fsync's pooled ratio is +2.6%.
- Rows where the Breenix median is within 3% and the ratio moved with the paired Linux run (as in DEV-82(1) and (2)): disk.stat (Breenix -1.1%), network.scp-upload (-0.2%), compile.yes-dev-box (+2.9%).
- Split rows, whose direction differs between the three pairs and whose pooled ratio moved at most 3.4% (DEV-105(1)): disk.unlink (+3.4% pooled, Breenix +0.6% pooled), ssh.round-trip (0.30 → 0.30), network.tcp-host-to-guest (above).

## 13. M2 as built (lane P, December 2)

Decisions and deviations from the M2 design in section 6 (U2), each with its reason (DEV-39(2), DEV-175).

- **The guard is an owner-only flag.** `ThreadCache::enter` loads the state with a relaxed load, stores BUSY with a relaxed store and issues a compiler fence; leaving issues a compiler fence and stores IDLE. On the guest's ARMv8.0 targets the acquire compare-exchange it replaces was an LDAXRB/STXRB loop, and the release store an STLRB. A signal handler on the owner's stack that interrupts between the load and the store runs to completion and leaves IDLE behind; one that interrupts later sees BUSY and goes to the central heap, as it did before.
- **A raw clone is kept out by its stack, not given state at clone time.** The design gives each raw clone its own allocator state when it is created. A raw clone is the program's own `clone` call, so libc has no hook in it, and without CLONE_SETTLS the clone keeps its creator's thread pointer and so finds its creator's descriptor. Breenix's thread clone requires a stack of the clone's own (`kernel/src/syscall/clone.rs`), so each cache records its owner's stack bounds and `enter` takes the central path when the stack pointer is outside them. libc binds the main thread's cache at startup to the stack `initial_stack` reports, and each pthread's cache in `pthread_create` before the clone that starts it. Reason: this keeps the state one-owner without changing the clone path or the descriptor layout seen by other code. Its cost is 8 instructions per malloc/free pair (below).
- **What the stack bound does not cover, and what it sends to the central heap.** A raw clone whose stack the program carved from inside its creator's own stack range passes the check and would share the cache, because the stack pointer is the only thing that tells libc's lookup the two apart. A handler on an alternate signal stack, a main thread whose stack grows past the bound it had at startup (a raised RLIMIT_STACK), and code a program runs on a stack segment it switched to itself (rustc's `stacker`, below) allocate from the central heap: correct, and slower than the cache. On the host that central pair costs 271 instructions and 15.1 ns, against 11.1 ns for origin/main's cache pair (the cost check's fixture with the cache bound to an empty range).
- **Fork abandons the other threads' reservations.** With plain stores, a copied cache page of another thread can reflect part of an edit, so the fork child keeps the survivor's own cache and leaves the others' cached blocks reserved, as the direct-fork path already did. The CACHES list, `recover_caches` and the deferred recovery for a fork from a signal handler are removed. The memory a child loses is what other threads held in their bins at the fork: at most 8 blocks per class for classes up to 2 KiB, 6 at 4 KiB and 2 above (twice `batch`, the bin limit in `ThreadCache::push`).
- **Test (1) counts atomic steps, and reports instructions and time.** `tests/libc_malloc_cost_test.py` builds the allocator for the host with ARMv8.0 atomics (`-lse,-rcpc`, as the guest targets) and bounds the atomic and release instructions in `malloc` and `free` at 0; origin/main has 5 in each. It also prints the instructions per pair (host instruction counter) and the time per pair. A bound on the instruction count alone does not separate the two: on this host origin/main runs 113 instructions per pair and the new code 121, while the time per pair fell from about 11.1 ns to about 3.0 ns, because the exclusive pair and the release store, not the instruction count, set the cost. The check runs on Apple-silicon macOS hosts and reports that it did not run elsewhere.
- **The headerless small block is not built; it needs a coordinator decision.** The design reads a small block's class from "its page-aligned arena header". An arena is up to 256 KiB (`MAX_ARENA_BYTES`), mapped at any page boundary, so a block on a later page has no way to reach its arena's header from its own address; finding it needs a new structure, either a page-to-arena map or arenas aligned to their size (an over-map and trim per arena). Telling an arena block from a separately mapped one without reading the block's own header needs the same structure. The header's size word is also load-bearing: a small block can cover a run of several slots after an in-place `realloc` (`run_slots`), and `free` and `malloc_usable_size` take the run length from it. Each of these is a data-structure change, which the brief reserves for the coordinator. On cost, a lookup in such a map is three dependent loads against the header's two loads from the block's own cache line, so it is not clear it would save time. Check-first test (2) is therefore not delivered.
- **Host result:** 113 → 121 instructions and about 11.1 → 3.0 ns per malloc/free pair, best of 7 runs of a million pairs each. Linux's figure in U2 is 5.3 ns per pair on the guest; the host figures predict the speed-up, not the guest's absolute time.

### M2's matched pair (December 2, ARM64 QEMU rig)

The pair ran 6:08 to 6:21 AM ET: `m2malloc-before-20261202` at origin/main 0a7248029 and `m2malloc-after-20261202` at 612e66698 (origin/main merged in), each half with its own Linux run. The acceptance boot (processes, libc and threads) passed 3 of 3 suites at 612e66698: 154, 260 and 143 cases, 0 failed. A miss is a ratio drop of less than half the predicted drop in log terms.

| Row | Ratio before | Predicted | Ratio after | Breenix before → after | Verdict |
|---|---:|---:|---:|---:|---|
| memory.malloc-1t | 2.07 | 2.12 → 1.21 | 1.07 | 11.13 → 5.75 ms | hit (log drop 0.66 against 0.56 predicted) |
| memory.malloc-4t | 1.65 | 1.94 → 1.14 | 1.23 | 12.49 → 6.71 ms | hit (log drop 0.29 against 0.53 predicted; the before half's Linux median, 7.57 ms in 5.43 to 8.43, is high) |
| compile.yes-dev-box | 1.79 | 1.95 → 1.91 | 1.80 | 0.219 → 0.222 s | miss |
| compile.bld | 1.53 | 1.53 → 1.51 | 1.55 | 3.662 → 3.703 s | miss |
| compile.bmake | 1.51 | 1.51 → 1.49 | 1.51 | 4.748 → 4.792 s | miss |
| compile.bcc | 2.00 | 1.97 → 1.95 | 1.95 | 13.65 → 13.83 s | hit on the ratio (1 sample; Linux moved 6.83 → 7.11 s) |
| compile.bobj | 1.55 | 1.59 → 1.58 | 1.58 | 0.4645 → 0.4704 s | miss |

Where the missed rows' time goes, from `scripts/bench-qemu-arm64.sh profile --run m2malloc-miss-20261202 --warmup` at 612e66698: user time is librustc_driver (12,458 of bld's 13,137 user samples, 15,697 of bmake's 16,503), with libc.so at 4% of user samples in bld and bmake, 6% in bobj and 10% in yes-dev-box. Kernel time is mostly mmap, munmap and mprotect: bld makes 28,768, 27,506 and 9,304 of them (0.67 CPU-s together), bmake 33,746, 32,482 and 11,216.

**The compile rows miss because rustc allocates off its own stack.** rustc runs its queries under `stacker::maybe_grow` (stacker 0.1.21, from rustc's Cargo.lock). stacker learns the current stack's limit only on the operating systems it lists; the hosted rustc's target names `"os": "breenix"`, so stacker's fallback reports no limit, and `maybe_grow` then switches to a fresh mapped segment (mmap, a PROT_NONE guard by mprotect, munmap after) for each call made from the thread's own stack. Calls nested inside a segment run there. Where psm cannot switch stacks, stacker runs the call in place instead; the counts show the switch is taken here, since the segment path makes one mprotect per switch and bld makes 9,304 mprotect calls against 41 clones (thread guard pages) and a few per loaded object (RELRO). So most of rustc's work, and so most of its allocation, runs on such segments, outside the stack bound M2 checks, and takes the central heap: 15.1 ns per host pair against 11.1 ns at origin/main and 3.0 ns on the owner's stack. The compile rows therefore do not get M2's gain, and the off-stack pairs cost more than before.

Rows over 3% worse in the pair against their own Linux run:

- **process.rustc-first-output:** ratio 1.92 → 2.13; Breenix 5.43 → 5.62 ms (+3.5%, ranges overlap: 5.13 to 114.3 and 5.13 to 55.0 ms). The nine Breenix medians recorded on December 2 in the K1 and W1 pairs and this pair's before half span 5.16 to 5.53 ms, so 5.62 ms lies 1.6% above them. The stacker path above is a code mechanism that makes rustc's allocation slower than at origin/main, so this row is not put down to host variance. It is the reason the PR is a draft.
- **compile.hello-object:** ratio 1.47 → 1.60; Breenix 12.76 → 13.35 ms (+4.5%, ranges overlap), inside the same nine runs' 12.72 to 14.90 ms. DEV-105(1) found this row's same-head runs differ by 3.9%. The stacker mechanism reaches it too.
- **compile.rustc-vv:** ratio 1.93 → 2.09; Breenix +1.9%. The ratio moved with the paired Linux run (3.37 → 3.16 ms).
- **disk.sequential-write:** ratio 1.53 → 1.62; Breenix 0.527 → 0.556 s (+5.4%, ranges overlap), inside the 0.527 to 0.574 s of the three runs since pooled writeback merged. M2 does not reach it (DEV-114(1)): its timed region makes one allocation, for the file name, then writes a buffer allocated before the clock starts.
- **disk.fsync** (Breenix -1.2%) and **disk.walk** (Breenix +2.1%, ranges overlap): the ratios moved with the paired Linux runs.

**Decision for the coordinator.** M2's owner check can only tell a raw clone from its owner by the stack pointer, so code that switches stacks itself loses the cache. Three ways forward, each outside this brief's lane or authority:

1. Teach stacker Breenix's stack limit (a `[patch]` of stacker in the Rust fork, using libc's `pthread_getattr_np`, whose main-thread answer comes from `initial_stack`). rustc would then run mostly on its own stack and get M2's fast path, and bld would lose most of its 9,304 mmap, mprotect and munmap triplets. This is toolchain work.
2. A per-thread identity register written by the kernel (for example TPIDRRO_EL0 holding the thread ID), so the owner check needs no stack bound. This is a user ABI change.
3. Keep origin/main's compare-exchange guard for callers off their stack, in a second per-thread cache. A raw clone would then share that second cache with its creator's off-stack code, which check-first test (3) forbids.

### M2 review round 1 (December 2)

The #3468 review at c8f34712d raised one Critical and five Majors. One Major is closed. One Major is answered in part, and the rest of it is open. The Critical and the other Majors wait for a coordinator ruling, so the PR stays a draft.

- **Critical: a raw clone whose stack lies inside its creator's range shares the creator's cache. Confirmed and open.** The new check `a_raw_clone_on_a_stack_inside_its_creators_never_uses_its_creators_cache` (e1ebe4d05) binds the creator's range to cover the clone's stack. It fails at this round's head: 16 of the clone's 16 blocks were the creator's cached block. Two such callers on different CPUs can both load IDLE and pop the same entry. The stack pointer is the only per-thread value libc's lookup can tell apart, so a fix needs one of these. Each changes the user ABI or reverses the M2 design, so the choice is the coordinator's (DEV-39(2)):
  1. a thread identity the kernel writes per thread, for example TPIDRRO_EL0 holding the thread ID, with a counterpart on x86-64;
  2. a CLONE_VM child made without CLONE_SETTLS starts with no thread pointer, so it finds no descriptor and takes the central heap (such clones also lose TLS, errno included);
  3. origin/main's compare-exchange guard, which gives up M2's gain;
  4. accepting the limitation as documented above.
  Option 1 would also give rustc's stacker segments the fast path, because the owner check would no longer depend on the stack.
- **Major: a fork child no longer reclaims idle siblings' cached blocks. Confirmed and open.** The owner's plain stores give a copied sibling bin no ordering. Reclaiming it again needs a release store on each cache exit, which test (1) bounds at 0 steps, or a fork that quiesces the sibling threads. Both are design changes to the guard. The cost is each sibling's bin contents at the fork: at most 8 blocks per class up to 2 KiB, 6 at 4 KiB and 2 above, about 170 KiB per sibling, and their arenas cannot be unmapped. The review's other two fork points are already on origin/main: a raw clone's hold taken for the survivor's own, and a bare fork syscall with no lock recovery. They are filed as #3471.
- **Major: no arena-header classification. Open.** This is still the data-structure decision recorded above. The review found no misclassification of valid pointers by the per-block tag.
- **Major: the tests miss the critical case. Answered in part.** The in-range check above is the missing case, and it is red. The signal and fork checks pass on origin/main, because they cover properties origin/main's guard already had; DEV-175 asks for them "under the new guard", so they guard against a regression and have no form that fails on main.
- **Major: no enforced fast-pair cost bound. Closed (babd2d5cd).** `tests/libc_malloc_cost_test.py` now bounds the warm pair at 140 retired instructions. It also measures the same pairs with the cache bypassed and requires that central pair to exceed the bound, so a warm pair routed to out-of-line code fails. At this round's head: 121 instructions and 3.04 ns per warm pair; 261 instructions and 14.81 ns per central pair; 0 atomic or release steps in `malloc` and `free`. Deviation from DEV-175's wording: no instruction bound can fail on origin/main, which retires 113 per pair against this head's 121. The bound origin/main fails is the step bound (5 steps in each function), and the instruction bound catches out-of-line routing.
- **Major: the other-row gate. Open.** The review is right that `rustc -vV` prints its version during option handling, before compilation queries, so the stacker profile does not explain `process.rustc-first-output`'s +3.5%. By DEV-82(2)'s 3% bar the row counts as a regression until it is settled, either by a profile of that case, which this round's brief does not include, or by the ruling on the owner check.

## 14. M2 round 2: the owner is the thread in TPIDRRO_EL0 (lane P, December 2)

Ruling DEV-178(1) replaces round 1's stack-bound owner check with a thread ID the kernel writes. Decisions and deviations, each with its reason (DEV-39(2)):

- **The register holds the `gettid` value, written with the thread pointer.** `install_thread_registers(tpidr_el0, thread_id)` in `kernel/src/arch_impl/aarch64/context_switch.rs` writes TPIDR_EL0 and TPIDRRO_EL0 in one asm block, and the five dispatch sites that wrote TPIDR_EL0 call it: both context-switch restores (`restore_kernel_context_inline`, `restore_userspace_context_inline`), first entry to user mode (`setup_first_entry_inline`, for a thread created unstarted; section 15 corrects this item's first wording, which named it as a clone or fork child's path), and the IRQ and inline ret-based dispatches (`check_need_resched_and_switch_arm64`, `inline_schedule_trampoline`, with `new_id`, the thread whose dispatch record they install). Reason: these five were the kernel's only TPIDR_EL0 writes (`tests/arm64_thread_id_register_test.py` lists them), so the ID goes wherever the thread pointer goes; the cost is one MSR per dispatch.
- **Signal return and exec do not write the register.** The brief lists a signal return and an exec among the returns that write it. Both return to the thread already installed on the CPU, TPIDRRO_EL0 is per CPU, and no other kernel code writes it, so it already holds that thread's ID; a write there would store the value the register holds. Exec keeps the thread's ID (`adopt_exec_owner` moves the thread's row, not its ID).
- **The kernel's check-first test reads the source.** `tests/arm64_thread_id_register_test.py` requires the one writer, both registers in it, no other write of either register anywhere in `kernel/src`, and each of the five dispatches passing the ID of the thread it installs. As first committed it failed 3 of 4 tests before the change, not the 4 of 4 this section first said: `test_every_call_names_one_thread` found 0 calls on origin/main and passed. Review round 2 made it require the dispatches' calls (a31f30aa2), and it now fails 4 of 4 on origin/main's kernel source and passes 4 of 4 after. A signal return is covered only by the no-other-writer test, which fails on a write of either register anywhere outside the helper; no test runs a signal return. Reason: the writes are system-register instructions inside the scheduler's dispatch functions, which cannot run on the host, and DEV-30 allows no extra boot to show a guest check red. The acceptance boot runs the path.
- **libc reads the register on each cache entry.** `thread_id_register()` is a plain `mrs` with no `pure` option, so the compiler does not reuse a value across a call; a fork child runs under a new ID inside the function that called `fork`.
- **A thread binds its own cache.** libc binds at startup, first thing in a pthread's `entry` (round 1 bound in `pthread_create` before the clone), and in the fork child hook, which rebinds the survivor's cache to the child's ID when the survivor owned it in the parent (review round 2, below). Reason: the creator learns the child's ID only when `clone` returns, and the child can run first. A handler that runs in a new thread before the bind takes the central heap. A child of the bare fork syscall skips the hook and takes the central heap, as DEV-178(1) rules.
- **An unbound cache holds u64::MAX, and an ID of 0 leaves the cache unbound.** On a kernel that leaves TPIDRRO_EL0 at 0, a raw clone would read the same ID as its creator and match it.
- **x86-64 keeps origin/main's guard.** Its acquire compare-exchange, release store, CACHES list and fork recovery are back behind `target_arch` cfgs, and `bind_to_caller` is empty there. The descriptor-size assertion in `pthread.rs`, which round 1 removed with the CACHES list, is restored. The two raw-clone checks are AArch64-only: on x86-64 a raw clone shares its creator's cache under the compare-exchange guard, which is safe.
- **The round 1 checks changed only their binding call.** `a_raw_clone_on_a_stack_inside_its_creators_never_uses_its_creators_cache` (e1ebe4d05) and `a_call_on_a_separately_mapped_stack_uses_its_threads_cache` (new, 47d704798) called `bind_stack`, which is removed; they now call `bind_to_caller`. Their assertions are unchanged. The in-range check no longer needs the clone's stack pointer to set a range and only waits for it.
- **The cost fixture's central pair runs on a second thread.** Round 1 rebound the cache to an empty stack range; now a second host thread reaches the same descriptor, as a raw clone without CLONE_SETTLS does, and is turned away by the ID check.
- **Host results at the change (run once):** `tests/libc_malloc_interim_host.py` 21 of 21, including e1ebe4d05's check (red in round 1) and the segment check, 16 of 16 pairs on the thread's cache (0 of 16 before the change); `tests/libc_malloc_cost_test.py` 117 instructions and 3.02 ns per warm pair (round 1 121, origin/main 113), 260 instructions and 14.32 ns per central pair, 0 atomic or release steps.
- **Round 1 review points this settles.** The Critical (a raw clone inside its creator's stack range) and the off-stack `realloc` Minor are gone with the stack check. The fork sibling reclamation (#3474), the headerless small block (M2b, #3472), the stacker stack limit (#3473) and the raw-clone and bare-fork lock points (#3471) are filed under DEV-178(2) to (4).
- **ABI documents.** No ABI document existed, so this round adds `docs/abi/kernel-user-abi.md` (the register, as an additive Breenix user ABI) and `docs/abi/libc-abi.md` (what libc relies on).

### M2 round 2's matched pair (December 2, ARM64 QEMU rig)

The acceptance boot at 72976711e (8:27 to 8:28 AM ET) passed 3 of 3 suites: processes 154, libc 260 and threads 143 cases, 0 failed, memory reclaim PASS in each. The pair ran under the bench lock, each half starting at a 1-minute load below 4: `m2tid-before-20261202` at origin/main 0a7248029 (8:40 to 8:49 AM ET) and `m2tid-after-20261202` at 72976711e (9:09 to 9:12 AM ET), each with its own Linux run, both recorded in Vigil. origin/main then moved to 0c371a51c (#3470, BreenFS only) and was merged in after the sitting. A miss is a ratio drop of less than half the predicted drop in log terms.

| Row | Ratio before | Predicted | Ratio after | Breenix before → after | Verdict |
|---|---:|---:|---:|---:|---|
| memory.malloc-1t | 2.21 | 2.12 → 1.21 | 1.08 | 11.64 → 5.84 ms | hit (log drop 0.716 against 0.561) |
| memory.malloc-4t | 1.64 | 1.94 → 1.14 | 1.41 | 12.79 → 7.74 ms | miss (log drop 0.151 against 0.532) |
| compile.yes-dev-box | 1.82 | 1.95 → 1.91 | 1.81 | 0.2310 → 0.2274 s | miss (0.006 against 0.021) |
| compile.bld | 1.55 | 1.53 → 1.51 | 1.54 | 3.947 → 3.873 s | miss (0.006 against 0.013) |
| compile.bmake | 1.50 | 1.51 → 1.49 | 1.50 | 4.979 → 5.096 s | miss (0.000 against 0.013) |
| compile.bcc | 1.99 | 1.97 → 1.95 | 1.98 | 14.22 → 14.60 s | miss (0.005 against 0.010; 1 sample) |
| compile.bobj | 1.56 | 1.59 → 1.58 | 1.53 | 0.5025 → 0.4926 s | hit (0.019 against 0.006) |
| process.rustc-first-output | 1.93 | not predicted | 2.04 | 5.488 → 5.576 ms (+1.6%) | round 1's +3.5% does not recur |
| compile.hello-object | 1.57 | not predicted | 1.53 | 14.71 → 13.33 ms (−9.4%) | round 1's +4.5% does not recur |

**malloc-4t misses on the ratio because its Linux half moved.** Breenix fell 39.5% (12.79 to 7.74 ms). The Linux medians were 7.80 ms before and 5.48 ms after, and this row's Linux samples span 2.69 to 9.02 ms inside one half; across the recorded December 2 runs the Linux median is 5.24 to 7.80 ms. Round 1's after half measured Breenix 6.71 ms (range 6.47 to 7.03) against this round's 7.74 ms (6.50 to 8.71); the ranges overlap. The profile below finds no central-path work in the row.

Where the missed rows' time goes now, from `scripts/bench-qemu-arm64.sh profile --run m2tid-miss-20261202 --cases malloc-4t,yes-dev-box,bld,bmake,bcc --warmup` at 7d57492f7 (the merge head; rig rebuilt there):

- **malloc-4t:** user time is 0.025 CPU-s of a 0.045 CPU-s window, with 101 of 101 user samples in bbench, whose allocator is linked in: `malloc::allocate` 47.5% of user samples, `free` 19.8%, Rust's `RawVec::deallocate` and `alloc_impl` wrappers the rest. The central path's `refill` and `drain_or_put` (kept out of line) take 0 samples, and the window makes 13 futex calls in all, so the pairs ran on the cache: about 6.2 ms of user time per thread for its million pairs, against 5.84 ms for the 1-thread row. Idle is 39.3% of the window, the 4 threads' start and join.
- **The compile rows:** user time is librustc_driver (bld 13,016, bmake 16,473, bcc 34,832 samples); libc.so is 525, 622 and 1,293 samples, 3.6 to 3.8% of user samples (round 1: 4.0 to 4.1% in bld and bmake). The predicted drops (0.6 to 1.3%) are inside the rows' host spread. Kernel time is still mmap, munmap and mprotect from rustc's stacker segments (bcc 69,160, 68,059 and 20,972 calls, 5.1 CPU-s sampled together); that is #3473's toolchain fix, not the allocator's.

**Rows over DEV-82(2)'s 3% bar.** The gate is each row against its own Linux run.

- **Ratio worse by more than 3% while the Breenix median moved by 3% or less**, so the move is the Linux run's: compile.cargo-noop (Breenix +1.2%), compile.rustc-vv (+0.6%), process.rustc-first-output (+1.6%), memory.driver-touch and memory.driver-map-touch (+1.9% each), memory.driver-mmap (−3.5%) and process.fork-exec (−11.4%).
- **Breenix median worse by more than 3%, or with disjoint ranges, but the ratio flat or better**, so both halves of the host moved: disk.fsync (Breenix +9.0%, ratio 4.15 → 3.39), compile.bmake (+2.3%, ranges disjoint, ratio 1.50 → 1.50) and compile.bcc (+2.7%, 1 sample, ratio 1.99 → 1.98).
- **Both worse:**
  - network.tcp-host-to-guest: Breenix 689.6 → 637.0 MB/s (−7.6%, ranges overlap), ratio 1.44 → 1.52. Five runs of origin/main 0a7248029 on December 2 measured 600.7 to 691.5 MB/s (1.15x apart), and 637.0 lies inside them. DEV-105(1): same-head runs differ by more than the head-to-main gap.
  - disk.walk: Breenix 3.795 → 5.281 ms (+39.2%, ranges overlap: 2.79 to 5.20 and 3.96 to 6.88), ratio 3.09 → 4.19. Six runs of 0a7248029 on December 2 measured 2.72 to 4.64 ms (1.70x apart), more than this pair's 1.39x; 5.28 ms lies 14% above them and inside the December 2 runs of other heads (2.33 to 6.00 ms). By code, the walk's timed loop is `read_dir` on the owner's own stack, whose allocations were on the cache in round 1 too and now cost 117 instructions per pair against 121; the kernel change adds one MSR per dispatch. DEV-105(1) applies by the same-head spread.

**Readiness.** No row M2 reaches is worse than DEV-82(2) against its own Linux run once DEV-105(1) is applied to tcp-host-to-guest and disk.walk. malloc-1t keeps its hit. malloc-4t's ratio is a miss against its own Linux half (above), so DEV-178(5)'s "malloc rows keep their hits" does not hold as written, and the PR stays a draft for the coordinator's call on that row.

### M2 review round 2 (December 2)

Two Majors, both closed in this branch.

- **A raw clone's fork child adopted its creator's cache.** The child hook bound whatever cache the survivor's thread pointer reached. For a raw clone made without CLONE_SETTLS, that is its creator's cache, which the creator may have been editing with plain stores when the fork copied it. `a_raw_clones_fork_child_never_adopts_its_creators_cache` (f2b27188e) forks from such a clone with the creator between edits and inside one. Before the fix, the first child adopted the cache and popped the creator's block (status 3), and the second adopted it (status 1). The fix: libbreenix's `fork` reads TPIDRRO_EL0 before the fork system call and records it in the child, and the hook binds the cache only when its owner is that ID; otherwise it leaves the cache unbound. An owner that forked from a handler inside its own edit still rebinds, and its edit resumes in the child. Deviations, each with its reason (DEV-39(2)):
  - The ID passes through a libbreenix static that the hook takes (`take_fork_parent_thread_id`), not through an argument to `__breenix_after_fork`. Reason: libc.so exports that hook, and the toolchain manifests (`toolchain/rust-host/x1.json`, `x1-aarch64.json`) list it, so changing its signature would change an exported ABI.
  - When no ID was recorded, the hook leaves the cache unbound. Reason: a cache the hook cannot show the survivor owned is not safe to enter. This would cost the fast path only for a program that forks through its own copy of libbreenix and then calls the hook in a separate libc.so. Rust std forks through libc's `fork`, which goes through libc's libbreenix.
- **The check-first evidence overstated its coverage.**
  - The kernel check's fourth test passed on origin/main (above); a31f30aa2 fixes it.
  - Signal return is covered only by the no-other-writer test (above).
  - Both branches of the fork check ran the hook, and a host fork child keeps its thread's register value, so the check did not show that the hook rebinds. A test-only value in `thread_id_register` now gives a host fork child a new ID, as the kernel does. With the rebind removed, `a_fork_child_owns_and_uses_its_survivors_cache` fails (child status 1, no reuse). `a_bare_fork_child_takes_the_central_heap` covers the bare fork system call. Both new checks passed before the fix: they add coverage and are not checks for it.

## 15. M2 round 3: where bmake's and walk's time went (lane P, December 2)

The DEV-184 sitting measured, against origin/main 0c371a51c, disk.walk +5.9% and compile.bmake +8.0% (its Linux half +5.0%), over the 3% bar, with both malloc rows about 48% faster. Ruling DEV-186(2) names one mechanism to check first: a thread made some other way than libc's `pthread_create` would keep an unbound cache and send its allocations to the central heap.

**(a) The 4 ways a compile row's process gets a thread (pthread_create, process startup, fork, posix_spawn) bind a cache for the new thread's ID or exec before allocating, so the mechanism is not present.** From the code at 5f93ba454:

- Rust std on Breenix creates threads through `libc::pthread_create` (`library/std/src/sys/pal/unix/thread.rs` in the pinned fork, 666252fd; `target_os = "breenix"` adds no other spawn path). libc's `pthread_create` makes the only thread clone in libc (`CLONE_VM | … | CLONE_SETTLS`, `pthread.rs`), whose child starts in `entry`, and `entry` calls `bind_to_caller()` before anything else.
- The main thread binds in `startup`, which both the static crt (`crt.rs`) and the hosted shared library's `__breenix_libc_init` (`crt_shared.rs`, called by ld-breenix and by the hosted crt) run.
- libc's `fork` goes through `libbreenix::process::fork`, which records the forking thread's ID for the child hook; `vfork` is that `fork`. `posix_spawn`'s raw `clone(SIGCHLD)` child (`spawn.rs`) runs only its attributes, file actions and exec before the new image's `startup` binds again; it takes the central heap for any allocation it makes before the exec.
- libbreenix has no clone call site.
- The staged binaries the rig runs import thread creation only from libc.so: `rustc` and `cargo` (NEEDED `libc.so`) and `librustc_driver-0db8d0877f796b37.so` import `pthread_create` and `fork` and no `clone` (`llvm-readelf --dyn-syms` on the ak5 and ak7 stages). The image's `/lib/libc.so` is built from the tree under test (the after build's staging record names `/lib/libc.so` from `target/kd/aarch64`).
- A thread's ID cannot change under it: `install_thread_registers` writes TPIDRRO_EL0 from `thread.id()`, which is set when the thread is created (`process/manager.rs`), and exec's take-over of a thread group renames the process row, not the thread.
- The existing profile bounds the user side too. At the round 2 head, bmake's window has libc.so at 622 of 17,240 user samples (3.6%), user time 4.31 CPU-s in a 5.20 s window. All of libc.so is about 0.15 CPU-s, about 3% of the row's wall time, so no change inside libc's malloc can account for an 8% rise.

Deviations, each with its reason (DEV-39(2)):

- **No red host test for (a).** DEV-186(2a) asks for a host test that is red at 5f93ba454 if the mechanism is real. The code shows it is not, and the binding under test is a direct `bind_to_caller()` call in `entry`, which issues Breenix clone and futex calls and cannot run on the host; the host fixture's thread cache binds on first use, as `entry` does. (b) makes no change.
- **A counter of central heap entries by reason, read at exit.** `alloc_cache` counts each `refill` (malloc) and `drain_or_put` (free) by why the call left its cache: no cache, unbound, ID mismatch, busy, the owner's own bin refill or drain, or an oversize free. The counts are updated only in `refill` and `drain_or_put`, so the warm pair's code is unchanged, and only when the variable is set at startup: counting each central call raised the cost fixture's central pair from 260 to 292 instructions, and with the startup flag it is 260 again. `exit` appends one line to the file `BREENIX_MALLOC_STATS` names (`docs/abi/libc-abi.md`), which works for a program whose stderr cargo parses. `the_central_heap_counts_why_a_call_left_its_cache` checks that an unbound cache's pair and a raw clone's pair are counted under their own reasons and the owner's warm pair adds 0 to each column. The counter and its test are one commit: the test checks the new counter, not a fix.
- **The counter is read in a separate one-sample bmake run per half.** The rig's compile environment is fixed in `userland/bbench/rig.py` (lane S), so a driver outside the repository boots the stamped Breenix image as the rig does and runs the same bmake command with `BREENIX_MALLOC_STATS` added. origin/main has no counter, so its half has no reading; the after half's `unbound` and `id-mismatch` columns are the reading that matters.

**(c) The kernel half adds no instruction to a syscall return that keeps its thread.** TPIDRRO_EL0 has one writer, `install_thread_registers`. Its five callers are the dispatches that put a thread on a CPU: the two context-switch restores, first entry, and the two ret-based dispatches, each in the branch that installs a new thread. Each call replaces the TPIDR_EL0 write that origin/main made at the same point, so the added cost is one MSR per dispatch. A syscall or exception that returns to the same thread writes neither register. walk's +5.9%, a row whose profile is BreenFS and kernel allocator time with 0.2% user, has no explanation in M2's code; the re-check below decides it.

**Correction: a clone or fork child gets its ID from the context-switch restore.** Section 14 and round 2's kernel comment said a clone or fork child gets its ID in `setup_first_entry_inline`. fork (`process/manager.rs`) and clone (`syscall/clone.rs`) create the child with `has_started` set, so its first dispatch is `restore_userspace_context_inline`, which installs the ID too; `setup_first_entry_inline` serves threads created unstarted. The comment in `context_switch.rs`, `docs/abi/kernel-user-abi.md` and section 14 now say so. No code changes: each of the 5 dispatch sites installs the ID.

### M2 round 3's re-check (December 2, ARM64 QEMU rig)

The DEV-184 sitting again, under DEV-186(3), inside one `breenix-bench-sitting` lock hold (11:49 AM to 12:27 PM ET), not recorded in Vigil. Cases walk, bmake, malloc-1t and malloc-4t, two back-to-back `--count 5` runs per half, pooled to 10 samples per half with `series.series_rows`. Before: origin/main 0c371a51c, detached (`m2d186-before-a`, `-b`). After: 502b98d08, the code head of this round (`m2d186-after-a`, `-b`); later commits change comments and documents only.

| Row | Breenix before, median (range) | Breenix after, median (range) | Change | Gate | Linux before → after |
|---|---:|---:|---:|---|---:|
| disk.walk | 2.173 ms (1.988–2.552) | 2.220 ms (2.019–8.298) | +2.2% | pass (at most +3%) | 1.242 → 1.196 ms |
| compile.bmake | 5.101 s (4.824–5.643) | 4.727 s (4.697–5.004) | −7.3% | pass (at most +3%) | 3.298 → 3.149 s |
| memory.malloc-1t | 11.64 ms (11.29–12.57) | 5.70 ms (5.65–6.51) | −51.1% | pass (at least −25%) | 5.32 → 5.27 ms |
| memory.malloc-4t | 12.71 ms (10.50–14.01) | 7.66 ms (7.51–7.93) | −39.8% | pass (at least −25%) | 6.85 → 5.44 ms |

The gate holds. The code is the DEV-184 sitting's apart from the counter's startup flag, which is a load and a branch on the central path only. That sitting measured walk +5.9% and bmake +8.0%, and this one measures +2.2% and −7.3%; the Linux halves moved by −3.7% and −4.5% here. The two sittings differ by more than either row's gap from main, so the earlier rise reads as host drift (DEV-105(1)), with no cause found in M2's code (above).

**Central heap counters, one bmake run at 502b98d08** (`m2d186-counters-after-20261202`, the rig's bmake command with `BREENIX_MALLOC_STATS` added, Breenix guest only). 9 processes of the run wrote a line (the `comm` field does not name them, below). In 9 of 9, the `no-cache`, `unbound`, `id-mismatch` and `busy` columns are 0 for both malloc and free. The busiest process took the central heap for 1,410,524 bin refills, 912,600 bin drains and 76,482 oversize frees. The thread-binding mechanism DEV-186(2) asked about therefore does not occur in this row. origin/main has no counter, so its half has no reading. The `comm` field read `?` in 9 of 9 lines: the report's read of `/proc/self/comm` returned no bytes under this guest.

## 16. M2 round 4: the stats reporter's review (lane P, December 2)

Round 3's review found two faults in `malloc_stats.rs`, both from reading `BREENIX_MALLOC_STATS` from the live environment:

- **Critical: a set-ID program opened the file an inherited variable named.** A static set-ID program would append to a file its caller chose, with the program's credentials. `init` now returns without counting when the auxiliary vector's `AT_SECURE` is nonzero.
- **Major: exit read the live environment.** `report` looked the variable up after the atexit handlers, even when counting was off, so a peer's `setenv` or `unsetenv` could free the string it was reading. `init` now copies the name into a static buffer during single-threaded startup and publishes its length with a release store; `report` reads only that copy and returns at once when `init` copied no name.

`tests/libc_malloc_stats_host.py` compiles `malloc_stats.rs` against recording stubs and checks both. At 8d55185cf it fails 3 of 3; at the fix it passes 3 of 3.

Deviations, each with its reason (DEV-39(2)):

- **No `AT_SECURE` entry counts as set.** The kernel's exec writes an `AT_SECURE` entry (`kernel/src/exec_elf.rs`), so only a broken start lacks it, and failing closed there loses only a diagnostic.
- **Counting starts only with a usable name.** Round 3 counted whenever the variable was set and skipped the report for an empty or too-long name; counting with no report is wasted work, so both now wait for a name that fits the 256-byte buffer.

## 17. K5 PR 1: anonymous fault-ahead (lane P, December 2)

The design ruled in DEV-189(3), as built. PR 2, the pre-zeroed frame pool, follows under its own ruling.

- **Where the logic lives.** `kernel/src/memory/fault_ahead.rs` is core-only: the per-VMA window state, the window rule, the free-memory headroom rule, and the zero-fill sequence that `anon_map::handle_fault` runs for a private anonymous page once its VMA is found. The sequence is generic over a small space trait. `anon_map.rs` implements that trait with the kernel's own page-table lock, `zeroed_frame`, `Install` (so `install_absent` and `map_page`) and TLB flush. The host test `tests/anon_fault_ahead.rs` drives the same sequence through a counting fake page table and frame pool.
- **Which faults go ahead.** Only a zero-fill fault (the page is absent) in a VMA that is private, anonymous, writable and not executable, is not a shared-memory mapping, has no mmap reservation in progress, and was not mapped with `MAP_STACK` or `MAP_GROWSDOWN`. Stacks grow down, so pages ahead of a stack fault would go unused. A file-backed VMA does not reach this code (`anonymous_protection` sends it to `file_map`). A read-only or `PROT_NONE` VMA, which includes a guard region, is not writable, so it does not go ahead (`tests/anon_fault_ahead.rs`, `only_private_anonymous_writable_non_executable_non_stack_vmas_go_ahead`).
- **Executable pages.** On ARM64 an instruction cache need not see stores made through the data side (Arm ARM, instruction cache coherency), and a recycled frame may still have its previous owner's code in it. A page mapped ahead of a data fault would be published executable without that maintenance, so executable VMAs map no pages ahead. An ahead page can still gain execute later, through mprotect, and other paths gave kernel-filled frames execute with no maintenance on main. Since review round 2, `anon_map::sync_for_execution` cleans each frame's data lines to the point of unification, then invalidates each CPU's instruction cache once (`cache::clean_page_to_pou` and `invalidate_icache_all`, the two halves of `sync_user_page`, which `file_map` uses for its executable pages). It runs before the entry that allows the fetch is written, at seven sites: `Anon::zeroed_frame` for the faulting page of an executable private anonymous VMA; mprotect adding `PROT_EXEC`, for each mapped page in the range whose entry has `NO_EXECUTE`, before any entry changes; the eager anonymous mmap with `PROT_EXEC`; `map_prepared_frames`, for a page of an eager mmap made without `PROT_EXEC` whose VMA mprotect gave execute between two of its lock sections (review round 3: mprotect synced only the pages already mapped, and the later pages took the VMA's new protection); brk, whose heap is mapped without `NO_EXECUTE`, over its new frames outside its lock; and the mlock/`MAP_POPULATE` population and shared-memory first-touch installs when their flags allow execute (`tests/executable_frame_sync_structure.rs`). x86 keeps instruction fetch coherent with stores, so the helper does no work there.
- **A fault the run overtook.** A run ahead, or another thread on the same page, can map a page after a fault was taken on its absent entry and before that fault's first lock section. `fill` is told whether the fault found the entry absent (x86's P bit clear, or an ARM64 translation fault, status 0x04 to 0x07), and such a fault that finds the page mapped returns `Resolved`, so the access runs again. Neither architecture caches an invalid entry, and if the new entry still forbids the access, the retry takes a permission fault, which goes to the copy-on-write and signal paths as before. A fault taken on a present entry still returns `NotFile` (`a_fault_on_a_page_mapped_after_it_was_taken_runs_again`). On main this race was possible only between two threads on one page.
- **The window.** Each VMA holds one word, `FaultAhead`: the page right after its last fault's run, and that fault's window as a power of two. "The page right after the previous fault" means right after the last page that fault mapped, ahead pages included. In a forward touch, that is where the next fault lands. A fault on that page is a hit, and its window doubles: 2, 4, 8, then the cap of 16 pages. Any other fault, the first in a VMA included, is a miss and maps one page. The run is cut at the VMA's end. Sparse, strided and backward faults miss, so they keep one page per fault (`strided_backward_and_random_touches_take_one_fault_per_page`: 4 of 4 patterns). The word is read and written with relaxed loads and stores, and not with a read-modify-write. Two threads faulting in one VMA can overwrite each other's word; the worst result is a miss. Correctness does not rest on the word, because each page is still installed by `install_absent` under the page-table lock. A VMA split or a fork starts with a fresh word (`Vma::new`). A stale word left by mprotect, munmap or mremap costs at most one wrong hit, and that hit is still bounded by the VMA's end, by the page-table check and by the watermark.
- **The cap, 16 pages (64 KiB).** A fault's fixed cost (exception entry and exit, the regime, the VMA search, two lock passes) is paid once per run, and each ahead page costs only its frame, its zeroing and its `map_page`. At 16 pages the fixed cost falls to 1/16 per page, so a larger cap could save at most a further 1/16 of the fixed cost. Meanwhile, the memory mapped past a forward touch that stops grows with the cap. Sixteen 4 KiB pages are also the span of the ARM64 contiguous hint at a 4 KiB granule (Arm ARM, the Contiguous bit), which a later PR could set on these runs. Because the window doubles only on hits, the pages mapped ahead are never more than the pages the same forward run already touched, plus one. Touching 65,536 pages forward in one VMA takes 4 faults of 1, 2, 4 and 8 pages, then 4,095 faults of 16 pages, then one fault of 1 page: 4,100 faults in all, against 65,536.
- **Where ahead frames come from.** The faulting page's frame is taken first, exactly as on main, by `allocate_frame` with the reclaim slow path; if it fails, the fault fails as on main. Ahead frames come after it, in one call, from `allocate_frames_ahead`, which skips the slow path. Their number is capped by `fault_ahead_headroom`: the sum, over the zones, of free frames above the zone's low watermark plus its fallback reserve, read from the lock-free zone mirror. That sum is only a cap, since one zone's headroom can hide another zone under low. The take itself, `page_cache_cpu::allocate_ahead`, holds each zone in the allocator's order to its own floor under one hold of that zone's lock (inside this CPU's list lock, the order a refill uses): a zone below its low watermark plus its reserve gives 0 frames; otherwise this CPU's frames of the class go first, which leave the zone's count as it is, then the zone's own, each leaving it at or above the floor. It refills no CPU's list, because a refill moves a batch toward the zone's minimum before any level is read, and in round 1 a frame refused after such a refill went back to the list with the rest of the batch, stranding the zone below low (review round 2; `tools/kmem-host-tests` `an_ahead_take_*`, 3 cases). The floor is read before any frame leaves this CPU's list, so a take holds the list once and the zone's lock once; the cached-frame case counts both holds, since round 1's take-then-check sequence ended in the same frame counts there (review round 3). If no headroom is left or the take gives fewer frames than planned, the run is that much shorter. Ahead frames are zeroed before the page-table lock is taken, like the faulting page's. One `dsb ishst` then covers the whole run.
- **Installing.** Under the page-table lock, the faulting page is installed first through `install_absent`, unchanged. If it was `AlreadyMapped` (another fault won), the ahead frames go back to the allocator and the outcome is main's. If it `Failed` for want of a table frame while ahead frames are held, they go back and the install runs once more in the same lock hold, so speculation cannot take the frame main's install would have had (`ahead_frames_never_cost_the_faulting_page_its_table`). Only a second failure, or a first with no ahead frame held, is main's `OutOfMemory` (`the_faulting_pages_failures_are_unchanged`). Otherwise each ahead page goes through `install_absent` in address order. The run stops at the first page that is already mapped or fails to install, and frees the rest of its frames. One TLB flush covers the run: `flush_new_mapping` for a single page, as on main, and on ARM64 `tlb::flush_pages` (one `dsb ishst`, a `tlbi vaae1is` per page, one `dsb ish; isb`) for a longer run. The page-table lock is held through the flush, as on main.
- **Accounting is shared, not duplicated.** An ahead page is installed by the same `Install` with the same `page_flags(prot)` as the faulting page, so `map_page` gives it the same leaf custody record and frame mapping count. The frame census names it `memory/anon_map.rs`, the same file, so it gets the same owner (user pages) and mobility class. RSS (`MemorySnapshot::of`, `/proc/[pid]/status` VmRSS, `/proc/[pid]/stat` rss) and `mincore` walk the page table, so they count it. munmap, mprotect, madvise(MADV_DONTNEED) and fork's copy-on-write walk the same tables and leaf records, so they cannot tell an ahead page from a faulted one. No limit counts pages: RLIMIT_AS and RLIMIT_DATA count VMA bytes, and RLIMIT_MEMLOCK counts locked ranges. Counters of faults (the profile's fault-by-kind) count fault events, so an ahead page adds no fault, which is the point.
- **The single-page fault.** A miss runs main's zero-fill unchanged: two page-table lock passes in `handle_fault`, two presence walks (the first-section check and `install_absent`'s), one `map_page`, one frame allocation with 4 KiB zeroed and one flush. It adds the eligibility test and one relaxed load and one relaxed store of the VMA's word, about 11 host instructions for the word (`tests/anon_fault_ahead.rs` prints the figure), and it does not read the watermark (`a_single_page_fault_does_mains_work`). To keep the fault from growing, the change also removes a whole page-table lock pass from each mapping fault in an unreserved VMA. On main, `fault::mapping_fault` took the page-table lock before each lookup only to ask whether the VMA's mmap was still installing it. Only an exclusive holder of the mapping lock writes `Vma::reservation`, so the fault now reads it under the shared mapping lock it already holds. It takes the page-table lock only when the VMA is reserved and the page must be looked up (`anon_map::reserved_page_absent`). A single-page anonymous fault therefore takes two page-table lock passes where main took three. The first-section reservation check reads the VMA already found instead of searching the one-element slice again.

Deviations from DEV-189(3)'s wording, each with its reason (DEV-39(2)):

- **"The page right after the previous fault" is the page right after that fault's run.** In a forward touch, the next fault lands after the last page the previous fault mapped, ahead pages included. Read literally, the forward fault after each ahead run would be a miss.
- **Reservation is not part of `goes_ahead`.** `fill` returns before it plans a run when the VMA is reserved (the page waits for its mmap or is not this fault's), so the test would be dead.
- **`anonymous_protection` keeps its lookup on the one-element slice**, as on main. `tests/anon_fault_vma_test.py` lifts it out of the source and checks its cost, and the lock pass removed above is a larger saving than that lookup.
- **"Private anonymous writable" excludes executable VMAs** (review round 1). Ahead pages in a writable executable VMA would be published executable with no instruction-cache maintenance on ARM64; doing that maintenance per ahead page would cost a full instruction-cache invalidate each, for writable executable memory that only JITs map.
- **"The faulting page's own failure path is unchanged" is read as "fails only where main's would"** (review round 1). A failed install while ahead frames are held retries once without them, because held speculative frames are the only thing that could make it fail where main's succeeded.
- **The space trait takes ahead frames in one call, `ahead_frames(&mut [Option<Frame>]) -> usize`, not one `ahead_frame` per page** (review round 2). The zone floor has to be read and kept under the zone's lock, and one hold per run costs fewer zone-lock acquisitions than one per page. `fault_ahead::keeps` went with it; the floor is the allocator's, and its test moved to `tools/kmem-host-tests`.
- **brk's heap stays mapped executable, and its frames are synced** (review round 2). Mapping it `NO_EXECUTE`, as a heap on an NX system would be, changes what user programs may do and would need the suite run DEV-30 holds for the end; the sync keeps the current behaviour and costs one clean pass and one instruction-cache invalidate per brk growth on ARM64.
- **The round-2 Critical's check reads the source** (`tests/executable_frame_sync_structure.rs`). Cache maintenance cannot be observed off ARM64 hardware, and DEV-30 allows no boot for it here, so the check pins the call sites (seven since round 3) and the helper's clean-then-invalidate order.
- **The round-3 sync in `map_prepared_frames` runs per page, under the mapping lock** (review round 3). Only a page whose VMA gained execute after `sys_mmap` prepared its frames reaches it, which needs an mprotect racing the mmap, and the sync only cleans and invalidates caches; batching it outside the lock would need a second pass over the chunk for that rare case.

Review round 1 (Critical 1, Majors 2 to 4) also fixed the page-table host-test crate, which compiles `address_space_core.rs` and now includes `fault_ahead.rs` for its re-exported `install_absent`. The pair below was measured at d06a2133e, before the round 1 and round 2 fixes, and was not run again. On the forward read-write path, round 2 replaces the per-frame CPU-list pop and its refill with one CPU-list hold and one zone-lock hold per run; it adds no fault. The sync adds work only where execute is granted.

Measured (December 2, ARM64 QEMU rig, the pair `k5ahead-before-20261202` at main c87783fad and `k5ahead-after-20261202` at d06a2133e, 4:16 to 4:25 PM ET, each half with its own Linux run):

| Row | Ratio before | Predicted | Ratio after | Anonymous zero-fill faults, main to head (profile) |
|---|---:|---:|---:|---:|
| memory.anonymous-touch | 1.21 | 1.35 to 1.10 | 0.70 | 65,559 to 4,121 |
| compile.rustc-vv | 2.02 | 1.54 to 1.40 | 1.78 | 391 to 257 |
| process.rustc-first-output | 2.19 | 1.22 to 1.12 | 1.80 | 391 to 257 (same case) |

- **memory.anonymous-touch is a hit.** Its Breenix median halved (46.0 to 23.5 ms). The ratio of 0.70 lies below main's range for that day (1.18 to 1.82 over nine sittings of main, the before half included), and the fault count matches the 4,100 the design predicts.
- **The two rustc rows pass the timing rule but are misses by the work count.** Their within-half spread is above 800%, and their after ratios lie inside main's own range for that day (1.15 to 2.40 and 1.08 to 2.54), so DEV-187(5) decides them by work. Fault-ahead removes 134 faults from the case. At the per-fault saving that anonymous-touch shows (22.5 ms for 61,438 faults, about 0.37 µs each), that is about 0.05 ms, under 1% of the 7.1 ms row and short of the predicted 9%. The miss profile (`k5ahead-miss-20261202`, head, warm) shows where the time goes now: 1,393 copy-on-write faults take 1.45 ms (`resolve_cow_write` and the kernel memcpy lead the kernel samples), 924 file-backed faults take 0.81 ms, and the 257 anonymous zero-fill faults take 0.28 ms. User time is mostly ld-breenix's symbol lookup (`lookup_symbol`, memchr, bcmp) while loading librustc_driver. The gap plan's rustc predictions assumed anonymous zero-fill was the larger share; copy-on-write of the loaded images is, and that is the next fault target for these rows.
- **No row regresses by this change.** The geometric mean over 35 rows went from 1.369 to 1.366. "Main's range" below is the spread of a row's ratio over that day's five full sittings of main (`hl-main-20261202-a` and `-b`, `tg-main-20261202-a` and `-b`, and the before half). Rows whose paired ratio rose more than 3% were each settled in one of three ways:
  - **Inside main's own range for that day, with the work count where the spread is wide:** compile.hello-object (DEV-105(1)), disk.create, disk.fsync, disk.sequential-write, disk.walk, memory.driver-mmap, memory.malloc-1t, memory.malloc-4t, ssh.aes256-gcm-oz and ssh.round-trip.
  - **Breenix got faster, and only the Linux half moved:** disk.create, memory.driver-mmap, memory.malloc-1t, memory.malloc-4t, network.scp-upload, ssh.aes256-gcm-oz and ssh.hmac-sha256-o3.
  - **The code cannot reach the timed window (DEV-114(1)):** network.tcp-guest-to-host fills its buffer before its timer starts, and disk.fsync times only `sync_all`.

  The work counts for the two wide-spread disk rows go the other way from a regression. disk.walk's case takes 1,498 to 894 anonymous faults, and 0.06 ms more fault time against its 0.77 ms move. The sequential case takes 537 to 61 anonymous faults and 0.66 to 0.20 ms of fault time, and its time goes to the BreenFS writeback thread and `write`.

## 18. R1: ld-breenix symbol lookup for rustc's startup (lane P, December 2)

DEV-194(4) and DEV-204(3). Profiled at main 6596022cb before any code.

### Where rustc's startup time goes

The rig profile `r1-main-20261202` (detached tree at 6596022cb, one profiled sample per case after a warm-up) timed `rustc -vV` at 6.4 ms. Of its 18 user samples (4 kHz), 13 are in ld-breenix, about 3.25 ms. Page faults take about 2 ms: 1,393 copy-on-write faults take 0.91 ms, 924 file-backed faults 0.77 ms and 258 zero-fill faults 0.28 ms. The loader's own system calls (openat, fstat, mmap, mprotect) take under 0.5 ms. hello-object's profile has 14 of its 27 user samples in ld-breenix. Pooled with the six other profiles taken since L1 (December 2: `d2attr-miss`, `d2lock-miss` and `d4nodeadopt-miss` for hello-object, and `k5ahead-miss`, `k5ahead-work-main` and `k5ahead-work-head` for rustc-vv), there are 100 ld-breenix samples over 8 runs. That is about 3.1 ms per rustc start, split as follows:

| Function | Samples | Share | What it does |
|---|---:|---:|---|
| `memchr_aligned` | 33 | 33% | NUL search: in `Object::symbol` for each relocated symbol, and over each of the 20,122 dynamic symbols in `dladdr` |
| `bcmp` | 21 | 21% | the candidate name compare in `lookup_symbol` |
| `relocate_and_initialize` | 16 | 16% | the RELACOUNT pass and the generic record loop, inlined |
| `lookup_symbol`, `Resolver::lookup`, `bind`, `symbol` | 20 | 20% | Bloom, bucket and chain probes, records and per-index cache |
| `OnceCell::try_init` | 8 | 8% | the GNU hash of each name |
| `dl::address` | 2 | 2% | `dladdr`'s scan, outside its NUL searches |

The interpreter's `bcmp` is compiler_builtins' byte loop (six instructions per byte in `ld-breenix.so`), so a compare costs far more in the guest than on the Mac.

The work, counted by replaying the staged load set (rustc, librustc_driver, libc.so in scope order) through the loader core on the Mac with work counters:

- 16,286 symbolic records ask for S. The per-index cache answers 2,315, and 13,971 go through the scope lookup. 28 of those hit the name cache.
- **13,971 of 13,971 lookups take the GNU-hash path.** The ARM libc.so is linked with both tables (`build.sh --kd-libc`, `--hash-style=both`) and GNU is preferred, so no lookup falls back to SysV buckets. Per librustc_driver lookup there are 2.02 object probes (rustc's empty Bloom filter rejects, then the driver), 3.04 chain words and 1.0 name compare. 13,495 lookups end in librustc_driver, 476 in libc.so, none in rustc.
- **13,627 lookups (97.5%) end at the requesting object's own string.** The definition found is the same symbol table entry, so its name is the same bytes in the same string table.
- **Each such lookup reads its name three times.** It does one NUL search in `Object::symbol` (140 bytes on average), one GNU hash (140 bytes) and one compare against itself (141 bytes with the terminator), so about 5.9 MB in total.
- **`dladdr` reads 20,122 of 20,122 symbol names.** `Object::address_info` decodes each of the driver's 20,122 dynamic symbols through `Object::symbol`, which NUL-searches each name (2.68 MB per call), to keep the nearest one. librustc_driver imports `dladdr`, and the profile has `dl::address` samples in both rows.
- Mac timings (loader core, warm, best of 20): the whole scope relocates in 1.40 ms (1.57 ms first). Of that, the RELACOUNT passes take 0.26 ms, the lookups 0.73 ms (0.24 ms of it hashing) and the NUL searches 0.19 ms. One `dladdr` scan takes 0.41 ms (0.57 ms first).

Split of the startup time: relocation processing (the RELATIVE records and the record loop) is about 0.5 ms. Symbol lookup is about 2.0 ms: the compares, probes, hashes and the relocation's share of the NUL searches, splitting `memchr` by the bytes each part searches. `dladdr` is about 0.65 ms. Loading and mapping is kernel time: under 0.5 ms of system calls and 0.77 ms of file faults, plus the 0.91 ms of copy-on-write faults that the relocation writes cause.

### Ranked fixes, with predictions

Predictions take the saved time off the Breenix median of `hl-main2` (rustc-vv 8.78 ms, first-output 7.45 ms, hello-object 16.8 ms) and apply it to the brief's ratios (k5ahead3's after half: 2.04, 2.01, 1.30). Each row runs rustc's startup once.

1. **Read each symbol name once (this PR).** Two changes, measured by one oracle: name bytes read per resolved symbol, and NUL searches per `dladdr`.
   - (a) **Lookup.** When a hash-matching candidate's name starts at the same address as the query, the name is the same bytes, so only its terminator is checked and the compare is skipped. The NUL search and the GNU hash become one word-at-a-time pass over the name in `Object::symbol` for relocation, and its hash seeds the query. A self-defined lookup goes from three passes over its name to one, and a lookup that ends in another object from three to two. This removes about 97% of the `bcmp` samples and the relocation's share of `memchr`.
   - (b) **`dladdr`.** The nearest symbol is chosen from the symbol table's numeric fields. Only the chosen symbol's name is then NUL-searched. If that name has no terminator, which no linker writes, the old full scan runs, so that case also keeps the old scan's answer. The NUL searches per call go from 20,122 to 1.
   - Saving: about 1.7 ms per rustc start (21 of 21 `bcmp`, 33 of 33 `memchr`, about 3 other samples, over 8 runs, less about 0.03 ms of zero-byte tests added to the hash). The sampling error of 100 samples puts the range at 1.3 to 2.1 ms.
   - Predicted ratios: **compile.rustc-vv 2.04 → 1.64** (1.55 to 1.74); **process.rustc-first-output 2.01 → 1.55** (1.44 to 1.66); **compile.hello-object 1.30 → 1.17** (1.14 to 1.20).
   - Compile rows with Cargo builds (bobj, bld, bmake, bcc, yes-dev-box, yes-release) save about 1.7 ms per rustc process they start. That is under 2% of each row, inside their noise, so they are not named. cargo-noop starts no rustc.
2. **DT_RELR (not in this PR).** librustc_driver has 281,474 RELATIVE records in 6.9 MB of RELA. A RELR bitmap would be a few hundred KiB, which removes most of the 0.26 ms (Mac) RELATIVE pass and most of the RELA table's file faults. It needs a relink of the staged toolchain (a DEV-128 stage change) and RELR support in ld-breenix, which `Tags::parse` rejects today. Predicted about 0.4 ms per start: rustc-vv about 1.56 after fix 1.
3. **Copy-on-write of the relocated pages (kernel, not ld-breenix).** 1,393 copy-on-write faults (0.91 ms) come from the relocation writes into the driver's file-backed writable loads. This is the K5 copy-on-write work, not this lane's loader work.

Lazy binding cannot help here: librustc_driver and rustc carry `BIND_NOW` (`DT_FLAGS`), and ld-breenix relocates eagerly for both `RTLD_NOW` and `RTLD_LAZY`.

### Contracts kept

- **Each symbol binds to the definition it bound to on main.** Scope order is unchanged, and so are interposition (an earlier object's definition wins), weak handling (an unresolved weak reference gives 0) and the eligibility rules (defined, global or weak, default or protected visibility). The compare is skipped only when the candidate's name and the query start at the same address, and its terminator is still checked, so it accepts exactly the candidates the compare accepted. Versioned symbols are outside the loader's profile: `DT_VERSYM` is rejected at parse. No copy relocations are in the input profile (an unknown relocation kind is an error).
- **Lazy and eager binding:** both paths go through the same `relocate_impl`, and `dlopen` with `RTLD_LAZY` relocates eagerly, as before.
- **No ABI change:** `LoadedObject`, `Dl_info` and the dl dispatch table are unchanged, and `dladdr` returns the same symbol, including the last of several symbols at one address, as `max_by_key` chose.

### Fix 1 as built

- **Checks first** (`src/object/r1_checks.rs`, red on main). On the aarch64 fixture (GNU hash), a symbol its requester defines took 3 passes over its name (32 bytes for `dso_choice`) and takes 1 (11 bytes). A symbol an earlier object defines took 3 and takes 2. `nearest_symbol` took 6 NUL searches over libinner's 7 dynamic symbols and takes 1, the name it reports. The binding values are asserted first in each case.
- **Contract checks added with the fix.**
  - `scan_name` is checked against a byte search and the bytewise GNU definition, with names of length 0 to 80 and fillers 0x01, 0x7f, 0x80, 0x81 and 0xff.
  - A query at a name's own address that stops short of its terminator is rejected even with that name's hashes, on both architectures. Dropping the terminator check fails this test.
  - `nearest_symbol` gives what the full search gives at each even address within 64 bytes of `inner_function`. This holds with each other symbol aliased to `inner_function`'s address, and with each other symbol moved 2 bytes above it with an unterminated name. Taking the first of equal addresses instead of the last fails this test.
- **Host replay of the staged load set at the head.** The driver's passes over names went from 41,495 to 14,173 and their bytes from 5.89 MB to 1.97 MB (13,833 combined NUL and hash passes and 340 compares). Every lookup ends where it ended on main. claim-lint:ok: 13,495 of 13,971 in librustc_driver and 476 of 13,971 in libc.so on both trees (`r1-profile-main-mac.txt`, `r1-profile-head-mac.txt` in the lane notes). Relocating the whole scope on the Mac took 1.40 ms (1.57 ms first) and takes 1.25 ms (1.30 ms first). macOS's `bcmp` is word-wide, so most of the guest's `bcmp` saving does not show on the host. One nearest-symbol search on the driver took 0.41 to 0.62 ms (20,122 NUL searches) and takes 0.046 ms (1).

Deviations, each with its reason (DEV-39(2)):

- **A scope whose first object prefers SysV keeps the separate NUL search.** The combined pass computes the GNU hash. The x86-64 libc.so is pinned to SysV only (`build.sh`, `libc_hash_style=sysv`), so there the GNU hash would be extra work. The compare skip applies to both architectures.
- **`HASH_COMPUTATIONS` counts the combined pass as one GNU hash.** L1's `repeated_symbol_index_is_hashed_once` asserts one GNU hash per distinct index, and the combined pass is that hash.
- **dladdr's choice is made in two passes, not by changing `max_by_key`'s order.** The numeric pass admits a symbol whose name's first byte is in the string table and nonzero. Only an unterminated chosen name, which no linker writes, sends the search back to the old full scan, so the answer is the old scan's in that case too.

## 19. The copy-on-write fault's cost (lane P, December 2)

DEV-209(2). Profiled before any fix, at main ae9f3f55f plus profile-only counters (ddc4c975c, detached tree `ap-cowprof`).

### How it was measured

- **The instrument.** The `profile` kernel gains named work counters (dump version 3). A stopwatch laps through `handle_cow_fault_arm64` and `ProcessPageTable::resolve_cow_write`:
  - `enter`: the handler's start through the mapping and page-table locks;
  - `lookup`: the page walk and the sharing test;
  - `alloc`, `copy`, `unmap`: the frame allocation, the 4 KiB copy, and clearing the entry and its custody record;
  - `tlb`: the break-before-make invalidation (`tlbi vaae1is`, `dsb ish`, `isb`);
  - `map`: the new entry, its custody record and the `dsb ishst`;
  - `release`: the old frame's reference;
  - `exit`: the lock releases.
  Each lap reads CNTVCT again after recording, so the counters' own bookkeeping is in no stage. It is in the fault's total time (`FaultScope`), with the regime and the dispatch. Counts mark where a copy-on-write fault came from: `file.write-absent` (a store to an absent page of a private writable file mapping, which `resolve_file_page` maps read-only, so the store faults again and copies), `file.around-cow` (read-only neighbours fault-around maps in a private writable file mapping) and `cow.next-page` (a fault on the page after the same CPU's previous one in the same table).
- **The run.** `scripts/bench-qemu-arm64.sh profile --run cow-main-20261202 --warmup` on the ARM64 QEMU rig, one profiled sample per case, 10:50 to 10:56 PM ET at load 3.88 / 5.96, under `breenix-bench-sitting`. compile.rustc-vv and process.rustc-first-output share one case.
- **Trap entry and return** happen outside the handler, so the instrument does not see them. Section 5 (K-c) bounds them: anonymous-touch at main before K5 was 45.4 ms for 65,559 faults, 37.6 ms of it inside the handler, so 0.12 µs per fault or less goes to the user loop, entry and return together.

### Counts per sample

| Row | COW faults | copies | sole-owner upgrades | from relocation stores (`write-absent` + `around-cow`) | COW time, ms (mean µs) | anonymous zero-fill | file faults |
|---|---:|---:|---:|---:|---:|---:|---:|
| compile.hello-object | 1,393 | 1,375 | 18 | 1,351 (88 + 1,263) | 1.91 (1.37) | 1,039 | 1,990 |
| compile.rustc-vv, rustc-first-output | 1,392 | 1,373 | 19 | 1,351 (88 + 1,263) | 1.71 (1.23) | 257 | 924 |
| process.fork-exec (100 children) | 1,126 | 921 | 205 | 0 | 1.26 (1.12) | 321 | 0 |
| compile.bcc | 9,219 | 8,655 | 564 | 8,121 (531 + 7,590) | 10.30 (1.12) | 246,522 | 9,870 |
| compile.bmake | 10,780 | 10,049 | 731 | 9,472 (619 + 8,853) | 12.93 (1.20) | 113,593 | 12,786 |
| compile.bld | 10,622 | 9,963 | 659 | 9,472 (619 + 8,853) | 11.95 (1.13) | 95,496 | 12,685 |

- **Each rustc start copies 1,351 pages of private file data.** These are ld-breenix's relocation stores into librustc_driver's writable loads (section 18). 1,338 of rustc-vv's 1,392 faults are on the page right after the previous one, so the stores run forward. The first store in each 16-page fault-around window is two faults: a file fault that maps the cache page read-only plus up to 15 read-only neighbours, then a copy-on-write fault. Each neighbour is one more copy-on-write fault. bcc, bmake and bld start rustc six or seven times (8,121 and 9,472 pages).
- **fork-exec's copies come from fork, not files.** Per child there are 9.2 anonymous copies and 2.1 sole-owner upgrades, about 12.6 µs of the 103 µs profiled child.
- **The receipts' `cow_faults` counts each fault twice.** `trace_cow_fault` runs in `handle_cow_fault_arm64` and again in `resolve_cow_write`, and both calls raise `COW_FAULT_TOTAL`. So hello-object's 2,742 per sample (ledger line 716) is 2 × 1,371 faults. claim-lint:ok: fork-exec's `/proc/stat` delta in this run is 2,206 for 1,103 faults, receipt.json under the run's process.fork-exec. The pair below quotes the profile's counts.

### Where a copy-on-write fault's time goes

Pooled over the six cases, 34,532 faults, 32,336 of them copies:

| Stage | µs per fault | Share of the 1.16 µs in the handler |
|---|---:|---:|
| enter (locks) | 0.035 | 3% |
| lookup (walk, sharing test) | 0.034 | 3% |
| frame allocation | 0.082 | 7% |
| 4 KiB copy | 0.248 | 21% |
| unmap (entry and custody record) | 0.023 | 2% |
| **TLB invalidation (break-before-make)** | **0.366** | **32%** |
| map (entry, custody record, barrier) | 0.068 | 6% |
| release of the old frame | 0.016 | 1% |
| exit (lock releases) | 0.017 | 1% |
| regime, dispatch and instrument bookkeeping | 0.27 | 23% |

- **The invalidation is the largest stage.** The old entry is valid, so changing its output address takes break-before-make (Arm ARM, translation table updates): invalid, broadcast invalidate, wait for the other PEs' acknowledgement (`dsb ish`), then the new entry. A sole-owner upgrade costs 0.44 µs (2,196 upgrades pooled), most of it the same invalidation.
- **The copy is second.** It takes 0.27 µs in rustc-vv and 0.51 µs in hello-object, about 8 to 15 GB/s from a source that is often not in cache.
- **Against the anonymous fault.** A zero-fill fault takes 0.70 µs in rustc-vv and 0.895 µs pooled. Most of the COW fault's extra cost is the invalidation, which a new entry over an absent one does not need for break-before-make. K5 made anonymous faults cheap by mapping up to 16 pages per fault on a forward run: anonymous-touch takes 4,100 faults for 65,536 pages. A forward run of relocation stores is not amortised that way; it pays one fault, one invalidation and one copy per page (1,392 faults for 1,351 relocated pages in rustc-vv).

### Which copy-on-write faults could be avoided outright

- **Relocation stores into private file pages: the second fault and the invalidation.** The page is absent when the run reaches it, or was mapped read-only only by fault-around. A store to an absent page could copy at once and map the copy writable, as one fault with no read-only stage, so no valid entry has to be broken. The copy itself stays: a private store must not change the cache page.
- **Sole-owner upgrades after fork:** 205 per 100 fork-exec children, 564 in bcc. They come from parents whose children have exec'd. A real vfork or posix_spawn (audit, process lane) would avoid them; fork-exec is already 0.55× Linux.
- **Zero pages:** 0 of 32,336 copies. Anonymous memory is filled with a fresh zeroed frame per page (`anon_map::zeroed_frame`); a file hole's shared zero frame would count under `file.write-absent` or `file.around-cow`, which are file pages.
- **Fork's anonymous copies** (921 per 100 children) are real copies of pages both sides may use.

### Ranked fixes, with predictions

The base is the R1 pair's after half (c6e9b490b, December 2): Breenix and Linux medians rustc-vv 6.83 / 4.68 ms, first-output 6.17 / 3.95 ms, hello-object 14.67 / 11.62 ms, fork-exec 0.116 / 0.212 ms, bcc 14.15 / 7.17 s, bmake 4.92 / 3.29 s, bld 3.79 / 2.51 s.

1. **Copy at the store's own fault (this PR).** A store to an absent page of a private writable file mapping takes a private frame, copies the cache page into it, syncs it for execution if the mapping is executable, and maps it writable. It maps no read-only neighbours, so the next page's store comes back the same way and not through break-before-make.
   - Removed per copied page: the invalidation (0.366 µs), the unmap and release (0.039 µs) and the copy-on-write fault's own lock and lookup passes. Added: the file fault's lookup, which is a binding lock and a record search. The first store of each window also loses its read-only install and its up to 15 neighbour installs.
   - Saving: 0.45 to 0.7 ms per rustc start, about 0.6 ms (1,351 pages).
   - Predicted ratios: **compile.rustc-vv 1.46 → 1.33** (1.31 to 1.36); **process.rustc-first-output 1.56 → 1.41** (1.38 to 1.45); **compile.hello-object 1.26 → 1.21** (1.20 to 1.22).
   - Not reached, or too small to see: **process.fork-exec 0.55 → 0.55** (it copies no file pages); **compile.bcc 1.98 → 1.97**, **bmake 1.50 → 1.50**, **bld 1.51 → 1.51**. Their 8,121 to 9,472 pages save about 3 to 4 ms against rows of 3.8 to 14 s.
   - Work-count oracle: a forward store over N pages of a private writable file mapping takes N + ⌈N/16⌉ faults and N break-before-make invalidations on main, and N faults and 0 invalidations at the head, with N copies on both. The profile counter: COW faults per rustc start fall from 1,392 to the 19 sole-owner and anonymous ones.
2. **Store fault-ahead for private file mappings (not built).** Copy the following absent pages of a forward store run in the same fault, with K5's doubling window. This removes the remaining fixed cost per page (about 0.45 µs in the handler plus entry and return) for about 1,290 pages. Predicted about 0.7 ms more per rustc start: rustc-vv about 1.18, first-output about 1.23, hello-object about 1.15.
   - **It needs a ruling first.** It copies pages before their own store, so those pages stop showing later changes to the file sooner than they do now. POSIX leaves that unspecified for `MAP_PRIVATE`. But `docs/plans/e3-page-cache.md` section 10 says the first store to a page copies it, and `mapped_coherence.rs` holds private readers to the file's later stores. That is a subsystem contract, not a detail (DEV-39(2)).
3. **Invalidate only the CPUs that can hold the address space's ASID (not built).** This keeps a per-address-space set of CPUs that ran its ASID in the current generation, and uses a local `tlbi` when that set is only this CPU. It would cut the 0.366 µs stage from fork copies and sole-owner upgrades: fork-exec about 4% (0.55 → 0.53). It would also apply to the other broadcast invalidations (munmap, mprotect, the anonymous fault's new-entry flush). It changes the TLB maintenance interface, so it is the coordinator's call.

### Contracts kept by fix 1

- **No process observes another's writes through a shared frame.** A private file page is made writable only on a frame the fault just allocated and filled. `entry_flags` keeps a cache page read-only in a private mapping, as on main, and fix 1 adds no path that maps it writable. The copy is taken under the file's map lock, which keeps the cache page from being replaced or reclaimed meanwhile.
- **Reference counts stay exact.** The copy is mapped through `map_page`, which records it as an owned leaf with one reference, the same state a copy-on-write break leaves. So fork, exit, munmap, mprotect and madvise handle it as they handle a broken page. The cache page's references do not change, because fix 1 does not map it on this path. A frame taken for a fault that ends another way (a racing install, a fill, a parked copy, a signal, a failed install) goes back to the allocator.
- **Break-before-make.** The copy goes into an entry that was invalid, under the page-table lock that the fault holds from the absence check to the install. Neither architecture caches an invalid entry, so no old translation needs removing. The read path's other entries are unchanged.
- **Instruction-cache sync.** In an executable private mapping, the copy is cleaned to the point of unification and the instruction cache invalidated before the entry is written, as the copy-on-write copy is (K5 PR 1's rule).
- **Memory.** A store can no longer leave read-only neighbour entries behind. Each page gets a private frame only when its own store reaches it, as before.

### Results (fix a18ceeac8, December 3)

**The build.** `resolve_file_page` runs `private_store::map_absent` over a `FileFault` table. Choices the brief left open (DEV-39(2)):
- The copy's frame is taken before the map lock, so the allocator does not run under it. It comes from `anon_map::user_frame`, so the census counts it as user pages; a frame allocated in `file_map.rs` would count as the page cache.
- A `dsb ishst` orders the copy before the entry that publishes it, for another thread of the space that reaches the page at once.

**Checks.** `tests/private_file_store.rs` fails 2 of 6 on main's sequence (check commit 5fd6c09a6) and passes 6 of 6 at the head. `executable_frame_sync_structure` passes 9 of 9.

**Acceptance boot.** One ARM64 QEMU boot at a18ceeac8 ran dynamic, rustc and files-io in one sequence (booted 11:33 PM ET, December 2; serial in the lane's notes). The results were dynamic 4 of 4, rustc 3 of 3 and files-io 219 of 219, with memory reclaimed in each.

**The matched pair.** One script ran both halves under `breenix-bench-sitting`:
- before half: from a detached tree at origin/main 262819e54, 12:11 AM ET, load 3.97 / 5.95;
- after half: from a detached tree at a18ceeac8, 12:21 AM ET, load 3.86 / 4.82.

Both halves are recorded in Vigil as `cowfault-before-20261202` and `cowfault-after-20261202`.

| Row | Ratio before | Predicted | Ratio after | Breenix median before → after | Linux median before → after | Verdict |
|---|---:|---:|---:|---:|---:|---|
| `compile.rustc-vv` | 1.44 | 1.33 | 1.37 | 6.38 → 5.61 ms | 4.44 → 4.10 ms | hit |
| `process.rustc-first-output` | 1.59 | 1.41 | 1.49 | 5.84 → 5.08 ms | 3.67 → 3.41 ms | hit |
| `compile.hello-object` | 1.31 | 1.21 | 1.37 | 13.75 → 13.39 ms | 10.48 → 9.78 ms | MISS |
| `process.fork-exec` | 0.52 | 0.55 | 0.55 | 0.110 → 0.109 ms | 0.213 → 0.198 ms | no drop predicted |
| `compile.bcc` | 2.05 | 1.97 | 1.98 | 14.83 → 14.26 s | 7.22 → 7.21 s | no drop predicted |
| `compile.bmake` | 1.50 | 1.50 | 1.49 | 4.94 → 4.92 s | 3.30 → 3.30 s | no drop predicted |
| `compile.bld` | 1.50 | 1.51 | 1.52 | 3.82 → 3.79 s | 2.55 → 2.50 s | no drop predicted |

A miss is a ratio that fell by less than half its predicted drop in log terms. The two rustc rows dropped 0.050 and 0.065 against bars of 0.047 and 0.051. Breenix itself got 0.77 ms faster per rustc start, against the 0.6 ms predicted. Over the 35 rows, the geometric mean went from 1.347 to 1.417. That move is mostly unreached rows whose Linux side moved (below).

**The miss: compile.hello-object.** Its Breenix median fell 0.36 ms (2.6%). Its Linux median fell 0.70 ms (6.7%) in the same half, so the ratio rose. The miss profile `cowfault-miss-20261203` ran at a18ceeac8 (12:52 AM ET), and I compared it with `cow-main-20261202`:
- Copy-on-write faults fell from 1,393 to 54, and their time from 1.92 to 0.09 ms. The breaks' TLB invalidations went from 1,375 (0.43 ms) to 37 (0.02 ms).
- File faults rose from 1,990 to 3,242, and their time from 2.15 to 2.56 ms. They now include the 1,339 `file.store-copy` copies, and their mean fell from 1.08 to 0.79 µs.
- Fault time summed over the 3 kinds went from 5.24 to 4.15 ms, and the profiled window from 17.4 to 15.5 ms (one sample each).
- Anonymous zero-fill faults were 1,039 and 1,042, but their time rose from 1.18 to 1.51 ms. This PR does not change that path. One sample per side does not settle whether this is variance.

So the fault work the fix removes did leave this row; the code-side saving is about 1.1 ms of fault time. Where the row's time goes at the head: of 15.2 ms busy CPU, 5.6 ms is sampled in faults (4.2 ms in the fault table), 5.3 ms in user code (ld-breenix's `lookup_symbol` and `bind` lead), and 2.1 ms in kernel threads. The ratio miss comes from the after half's faster Linux run. That is a Linux move of 6.7% against a predicted ratio change of 4%, which is larger than this row's 5-sample pair can resolve.

**Rows that rose (DEV-82(2), DEV-105(1), DEV-114(1)).**
- **Reached rows** (the dynamically linked toolchain: the `compile.*` rows and `process.rustc-first-output`):
  - `compile.cargo-noop`: Breenix +19.4% (6.01 → 7.17 ms). The ranges overlap (5.23 to 7.43 against 5.30 to 7.65 ms), and Linux rose 16.6% in the same half (7.36 → 8.57 ms). The paired ratio went from 0.82 to 0.84 (+2.4%), inside the 3% bar. Within each half, the row's spread is 36% and 33% of its median.
  - `compile.bobj`: Breenix +1.1% and Linux +1.4%; the ratio fell 0.7%.
  - `compile.yes-release`: Breenix +1.1%; the ratio stayed 0.54.
  - The other 7 reached rows' Breenix medians fell. Two of their ratios rose more than 3% only because Linux fell more: `compile.hello-object` (above) and `compile.yes-dev-box` (Breenix -0.9%, Linux -4.5%).
  - Outside private file stores, the change adds one cost: a store no longer maps read-only neighbours, so a neighbour that is later only read takes its own read fault, which maps its window. In hello-object's profile, file faults that are not stores went from 1,902 (main's 1,990 less its 88 store faults) to 1,903 (the head's 3,242 less its 1,339 copies). That is one fault, far below these moves. I read the moves as the host, as in DEV-82(1). The coordinator may rule otherwise.
- **Unreached rows:** these are the disk, memory, network, ssh, `process.fork-exec` and `process.getpid` rows. They run static images (`bbench`, `bbench-exit`, `bsshd` and BusyBox). Exec maps their writable segments with entries already installed (`ExecImage::map`), so their stores break those entries as on main. The changed path runs only for a store to an absent page of a private writable file mapping made by mmap, and bbench's one file mapping (`bu-sys` `Mapping::new`) is read-only. I read their moves as host variance by the code (DEV-114(1)). Examples:
  - `memory.malloc-1t`: Breenix +43.5%, ranges disjoint; Linux +38%; ratio +3.8%.
  - `memory.driver-mmap`: Breenix +47%.
  - `disk.sequential-write`: ratio +50%, with Breenix -2.9%.
  - `network.scp-upload`: ratio +47%, with Breenix +0.4%.

### Review round 1 (PR #3497)

- **Major: the oracle could pass with main's production behavior. Closed (check 02c597726, fix 524ab6bdf).** The model in `tests/private_file_store.rs` decided `copy_now` itself, so a `resolve_file_page` that forced it off restored main's sequence with the oracle green. The same was true for a spare frame that was not taken, which `resolve_file_page` decided with its own inline condition. `the_kernel_fault_decides_the_copy_from_the_access_and_the_mapping` now reads `resolve_file_page`. Both the spare frame and `map_absent`'s `copy_now` must come from `copies_at_once` over the faulting access and the mapping, each input bound once, and `copy_resident` must take that spare. The check was red at 16d21e66d, on the spare's inline condition. The fix routes the spare through `copies_at_once`. At the fix, forcing `copy_now` to `false` makes the check fail, and so does a spare that is not taken (one run each, restored after).
- Deviation (DEV-39(2)): the call site is checked by reading its source, as `executable_frame_sync_structure` does, not by running it. `resolve_file_page` needs the kernel's page table, cache and locks, which a host test cannot link. The fault sequence itself stays driven through `private_store::map_absent`.

## 20. S1: newfstatat's fixed cost (lane P, December 3)

DEV-214(3b), after DEV-210(2). Profiled and counted before any fix, at main ff67534e5 plus profile-only counters (633034c72 and 884f2c331, detached tree `ap-statprof`).

### How it was measured

- **Tallies.** The `profile` kernel keeps per-CPU tallies of fixed-cost work: preempt_disable calls, IRQ-mask stretches opened, user copies and their bytes, mount-table and process-manager acquisitions, name and attribute cache probes, heap allocations and `sync` lock acquisitions. A newfstatat or getpid call adds its CPU's deltas to work counters only when it is clean: the same CPU at entry and exit, with no IRQ and no context switch there in between.
- **Stage marks.** `sys_newfstatat` marks five points, and a clean call that answers from the cache is split into: dispatch (syscall scope to handler), pathname copy-in, credential snapshot, cache-only resolve, stat encode and copy-out, and return. The tallies cost about 4 ns each, which would distort these times, so the stage times come from a second pass with the tallies compiled out (detached commit 52e88db3d, not for merge).
- **Unit costs**, timed in the guest at each capture start as the fastest of eight rounds of 256: a preempt pair, an IRQ mask and restore, a kernel `SpinLock` pair, a counter read, and the mount-table lookups (a virtual-cover probe, a cover probe, the namespace root's two lookups).
- **Runs.** `scripts/bench-qemu-arm64.sh profile --warmup` on the ARM64 QEMU rig under `breenix-bench-sitting`, one profiled sample per case:
  - `stat-main-20261203` (tallies; small-files, walk, getpid), 2:20 AM ET;
  - `stat-main-20261203-marks` (stage times; same cases), 2:30 AM ET;
  - `stat-main-20261203-cal` (stage times and mount-lookup costs; small-files), 2:36 AM ET.

### Counts per newfstatat

The bbench stat target is a 111-byte absolute pathname of about eleven components (`<home>/bbench/data/<run>/<sample>/<shard>/artifact-<n>.o`). 9,819 of 10,011 calls were clean.

| Work per call | newfstatat | getpid |
|---|---:|---:|
| user copies (bytes) | 112.95 (239.9) | 0 |
| preempt_disable calls | 22.98 | 1.00 |
| IRQ-mask stretches | 53.46 | 3.00 |
| `sync` lock acquisitions | 23.03 | 0 |
| mount-table acquisitions | 22.93 | 0 |
| name-cache probes | 11.46 | 0 |
| attribute-cache probes | 11.42 | 0 |
| process-manager acquisitions | 1.00 | 0 |
| heap allocations | 1.72 | 0 |

- **The pathname is copied in one byte per user copy.** `copy_path_bytes_from_user` calls `read_user_bytes(.., 1)` for each byte up to the NUL: 111 copies, plus one for the NUL, plus the 128-byte stat copy-out, for 113 copies and 240 bytes. Each byte also runs the legitimate-range check twice and grows the vector by one.
- **Each of the eleven components takes up to four locks** (11.46 name probes and 22.93 mount-table acquisitions per call). The cache-only walk (`namei::cached_stat_from`) probes the name set and the attribute set under one `SpinLock` each, one preempt pair apiece. It also asks the mount table for a virtual cover (`mount::virtual_cover`) and, for a directory, for a cover (`mount::enter`). Each of those takes the global `MOUNT_TABLE` mutex and scans the table. The namespace root costs two more lookups (`find_mount("/")`, `root_inode`) and `filesystem` one.
- **getpid's fixed path** is one preempt pair and three IRQ-mask stretches, with 14 ns from the dispatcher's scope to its result. newfstatat's own dispatch stage is 46 ns.

### Where a cache-only stat's time goes

Per clean cache-only call (9,449 calls, the `-cal` pass; the `-marks` pass agrees within 0.025 µs):

| Stage | µs | Share of 1.39 µs |
|---|---:|---:|
| dispatch | 0.045 | 3% |
| **pathname copy-in** | **0.309** | **22%** |
| credential snapshot | 0.079 | 6% |
| **cache-only resolve** | **0.932** | **67%** |
| stat encode and copy-out | 0.014 | 1% |
| return | 0.010 | 1% |

Unit costs in the guest: preempt pair 8.8 ns, IRQ mask and restore 4.4 ns, `SpinLock` pair 8.8 ns, counter read 9.4 ns, virtual-cover probe 7.7 ns, cover probe 7.2 ns, namespace root 14.0 ns.

The whole newfstatat, entry to exit, averages 1.84 µs over the 10,011 calls, because 4.4% of them miss the cache and walk. bbench times 2.01 µs per stat in this profiled sample, and the headline sitting (ledger line 736) has 1.977 µs against Linux's 0.596 µs.

- **The time is not where D9's miss profile put it.** D9 counted 15 of 50 newfstatat PC samples in preemption bookkeeping. The count puts 23 preempt pairs at 8.8 ns, about 0.20 µs or 15% of the handler, and that includes the lock each pair brackets. With 50 samples, sampling error and the masked-return skid (a sample due while IRQs are masked lands on the unmasking instruction) explain the difference. The largest single stage that can be removed outright is the byte-at-a-time copy-in.
- **Resolve's 0.93 µs** is about 85 ns per component: two `SpinLock` pairs (about 18 ns), two mount-table lookups (about 15 ns), and the rest in the probes themselves, the directory pin's reference count and the search-permission check.

### Ranked fixes, with predictions

The base is the headline sitting at ff67534e5 (ledger line 736): Breenix and Linux medians stat 19.77 / 5.96 ms (3.315), walk 2.496 / 1.507 ms (1.656), create 280.5 / 51.4 ms (5.454), unlink 179.6 / 27.8 ms (6.460), getpid 88.4 / 111.3 ms (0.795).

1. **Copy the pathname a page-bounded run at a time (this PR).** `copy_path_bytes_from_user` reads up to 256 bytes per user copy, stopping at the end of the page it starts in, and looks for the NUL in what it copied. Whether a byte can be read is a property of its page, so a run inside one page reads exactly when its first byte does. EFAULT, ENAMETOOLONG and ENOMEM then come out exactly as they do byte by byte, and no page after the NUL's own is touched. For ENOMEM, a run that does not fit the buffer's spare room is read into a 256-byte stack buffer first, and the buffer grows only for the bytes before the NUL (review of PR #3503: reserving before the read made a 128-byte pathname ending at a page boundary ENOMEM under heap pressure where the byte copy succeeds or is EFAULT; `tests/user_path_copy.rs`, `a_run_is_reserved_only_for_bytes_before_the_nul`).
   - Removed per pathname: 110 of 111 user copies for this path, and 220 range checks. The allocation stays. Predicted copy-in after: about 0.06 µs (one 256-byte copy, the NUL scan, the allocation), saving about 0.25 µs per pathname.
   - It reaches the syscalls that take a pathname through `copy_path_bytes_from_user` (openat, newfstatat, unlinkat, mkdirat, renameat, faccessat and others).
   - Predicted ratios: **disk.stat 3.315 → 2.90** (1.977 → 1.727 µs per stat); **disk.unlink 6.460 → 6.37** (one unlinkat per file); **disk.create 5.454 → 5.41** (one openat per file); **disk.walk 1.656 → 1.64** (about 105 directory opens in the timed listing). **process.getpid 0.795 → 0.795** (no pathname). The compile rows open and stat a few hundred paths per process start, well under 1% of their time.
   - Work-count oracle: user copies per pathname. Main makes one per byte through the NUL (70 for the test's 69-byte path); the head makes one per page the pathname touches (1, or 2 across a page boundary).
2. **One mount-table read per cache-only stat (not built).** Take the root mount, its root inode and filesystem, and the cover and virtual-cover keys inside the root mount under one acquisition. Then check each component against that copy. The walk's closing topology check already rejects an answer when the table changed meanwhile (every cover change calls `path_cache::topology_changed`). This removes 22 of 23 acquisitions and scans: about 0.17 µs by the unit costs, so **disk.stat about 2.90 → 2.65** after fix 1. Nothing else is reached. Its oracle needs to count acquisitions per cached stat through production namei, and the namei host harness (`tools/vfs-host-tests`) does not compile at main (#3492). It is the next S1 item once #3492 is repaired.
3. **Preempt pairs without masking IRQs (not built; needs a ruling).** ARM64's per-CPU preempt count masks IRQ and FIQ around each update (`update_preempt_count`), because a migration between reading TPIDR_EL1 and the store would charge the wrong CPU. A count kept in the thread needs no mask. That changes where the preempt count lives, a data-structure and per-CPU interface change (DEV-39(2)). Each `SpinLock` and preempt pair would get cheaper. For stat, about 23 × 4.4 ns, roughly 0.1 µs.
4. **The cache walk per component (not built; design).** After fixes 1 and 2, about 0.75 µs remains in resolve, mostly per-component probes. Linux's whole stat is 0.6 µs including its user side. Getting stat under about 1.5× needs a lookup that does not visit each component's name set and attribute set under separate locks, for instance a pathname-keyed attribute snapshot validated by the topology and the attribute generations. That is a new cache structure, so it comes to the coordinator as a design.
5. **The credential snapshot** (0.079 µs: the process-manager lock and its bookkeeping, a reference on the groups) and **dispatch** (0.045 µs) together are under 10%. Not ranked for now.

### Contracts kept by fix 1

- **Results.** The bytes before the first NUL are returned unchanged. The stat path after them is not touched, so the `struct stat` fields (times and nlink included), the AT_ flags and symlink handling are as on main.
- **EFAULT** exactly when a byte up to and including the NUL is outside the legitimate user ranges (`is_valid_user_range`) or cannot be read. A run whose tail leaves the legitimate ranges is copied a byte at a time with the per-byte check, so a range boundary that is not page-aligned behaves as before.
- **ENAMETOOLONG** exactly when the first 4,096 bytes hold no NUL. No read reaches past that limit.
- **No page after the NUL's is read.** The bytes a run copies past the NUL lie in the NUL's own page, which is mapped and readable because the NUL was read from it. They go only into the kernel buffer and are dropped.
- **Preemption.** Unchanged: the copy runs in the caller's context with preemption enabled, as on main, through the same fault-tolerant routine (`read_user_bytes`).

### Results (fix 1, PR #3503)

- **Check and fix.** Check commit e4f5045d9: `tests/user_path_copy.rs` fails 2 of 5 on main's per-byte copy (70 copies where 1 and 2 are expected). Fix a6284dae2: 6 of 6 pass.
- **Acceptance boot** at a6284dae2 (ARM64 QEMU, 2:47 to 3:05 AM ET): filesystem 28/28, directories 117/117, files-io 219/219, memory reclaim PASS for each.
- **Matched pair** (DEV-199(2)), the 35 rows, each half with its own Linux run, recorded in Vigil:
  - statfixed-before-20261203: detached origin/main ff5ee7be0, 3:55 AM ET, load 3.58 / 5.92;
  - statfixed-after-20261203: detached 570497df0 (the fix merged with origin/main), 4:01 AM ET, load 3.86 / 5.42.

| Row | Ratio before | Predicted | Ratio after | Breenix median | Verdict |
|---|---:|---:|---:|---:|---|
| disk.stat | 3.393 | 3.315 → 2.90 | 2.837 | 19.71 → 16.79 ms (−14.8%) | hit (log drop 0.179 against 0.134 predicted) |
| disk.walk | 1.542 | 1.656 → 1.64 | 1.404 | 2.231 → 2.120 ms (−5.0%) | hit (0.094 against 0.010); mostly Linux (+4.3%) |
| disk.unlink | 6.358 | 6.460 → 6.37 | 6.365 | 172.5 → 169.0 ms (−2.0%) | MISS (−0.001 against 0.014) |
| disk.create | 5.517 | 5.454 → 5.41 | 5.557 | 277.3 → 286.3 ms (+3.3%) | MISS (−0.007 against 0.008) |
| process.getpid | 0.759 | 0.795 → 0.795 | 0.796 | 85.66 → 89.55 ms (+4.5%) | no drop predicted; path not reached |

- **disk.stat's saving matches the count.** Breenix saved 2.92 ms per 10,000 stats, 0.29 µs per call, against the 0.25 µs predicted. The head's profile (statfixed-miss-20261203) counts 2.00 user copies per clean newfstatat (the pathname run and the stat copy-out; 384 bytes), against 112.95 at main. The other counts are unchanged: 22.98 preempt calls, 22.94 mount-table acquisitions, 23.03 `sync` locks. The copy-in stage is 0.044 µs, against 0.309 µs in main's marks pass.
- **Geometric mean over 35 rows: 1.342 → 1.374.** The rise is mostly Linux-side moves in rows this change does not reach. Examples: rustc-vv (Linux −20.7%), sequential-write (Linux −43.6%), malloc-4t (Linux −11.5%), cargo-noop (Linux +19.9%, Breenix −2.2%).

#### The two misses (statfixed-miss-20261203, small-files at 570497df0, 4:46 AM ET)

- **The predicted moves were below what five samples resolve.** Fix 1 removes about 0.25 µs per pathname. That is 0.9% of a create's 28 µs and 1.4% of an unlink's 17 µs. The rows' within-half spreads are 20% (create, 251 to 306 ms before) and 9% (unlink). The predictions were made from the count and were right about the work, but they are too small to show in these rows.
- **Per call, both syscalls got faster at the head.** One profiled sample each:
  - openat: 27.25 µs at main (stat-main-20261203) and 23.40 µs at the head;
  - unlinkat: 22.52 and 18.43 µs.
  Write, whose path this change does not touch, went from 4.56 to 5.69 µs in the same two samples. So a single sample moves by microseconds, well past the fix's 0.25 µs.
- **Where create's and unlink's time goes now.** Of the 0.530 s window, syscalls take 0.428 CPU-s: openat 0.191, unlinkat 0.170, write 0.040. BreenFS's commit worker takes 0.252 CPU-s of kernel-thread time. The top kernel functions:
  - `breenix_kmem_memcpy`, 13.0% (node copies);
  - BreenFS `btree::search`, 4.3%, and `Edit::change`, 2.2%;
  - the kernel allocator: `Front::allocate` 3.8%, `span_allocate` 3.6%, `KernelSmall::take` 3.5%, `large::deallocate` 3.1%, `finish_grow` 2.2%;
  - `OrderedMap::get`, 3.3%;
  - the scheduler and `pay_owed_wakes`, 3.2% and 3.1%.
  The pathname copy-in is now about 0.04 µs of a 23 µs openat. These rows' gap is BreenFS's create and unlink edit work, which is D8's subject, not newfstatat's fixed cost.

#### Rows more than 3% worse (DEV-82(2), DEV-114(1))

11 of the 35 rows are worse by more than 3%. Read against the code, 0 of the 11 is a regression by this change:
- **Reached, worse by more than 3%:** disk.create +3.3% (Linux +2.5%, ranges overlap). Its per-call openat fell in the profile above, and for a 111-byte pathname the change only removes work. process.fork-exec +4.1% (Linux +8.8%; ratio 0.544 → 0.521, better). exec copies one pathname per call through the same copy-in.
- **Not reached** (no pathname on the timed path; the code those rows run is the same on both sides):
  - process.getpid +4.5%, memory.anonymous-touch +9.2%, memory.malloc-4t +9.1% (Linux −11.5%), disk.sequential-read +6.6% (one open, then reads);
  - network.tcp-host-to-guest +10.6% (Linux +7.1%), network.tcp-guest-to-host +3.3%;
  - ssh.aes256-gcm-oz +6.8%, ssh.round-trip +3.4%, and ssh.aes256-gcm-o3 +4.4%. aes256-gcm-o3 is the one row with disjoint ranges, and its Linux side slowed 5.8% in the same half.
- **Shipped code.** Outside the `profile` feature, the change is the copy-in, an inlined `mount_table()` helper, and `sys_newfstatat`'s credential statement.

#### disk.walk's rise between line 709 and line 736 (DEV-215(2a))

- **The timed loop.** bbench's walk opens about 111 directories and reads 10,000 entries through getdents64, using `d_type`. It makes 11 newfstatat calls per profiled sample, so walk is mostly getdents64 and directory opens, not newfstatat.
- **How it was counted.** Two scratch trees carry the same instrument (S1's tallies plus clean getdents64 and openat calls, bf2b6c7a0's counters): 6596022cb plus the instrument (9eb5fe8eb) and ff67534e5 plus it (b18dfe2ae). Profiles statfixed-walk-6596022-20261203 (4:20 AM ET) and statfixed-walk-ff67534-20261203 (4:41 AM ET).

| Per clean call | getdents64 at 6596022cb | at ff67534e5 | openat at 6596022cb | at ff67534e5 |
|---|---:|---:|---:|---:|
| clean calls | 384 of 428 | 408 of 428 | 9,581 of 10,246 | 9,716 of 10,247 |
| entry to exit | 8.43 µs | 7.47 µs | 15.04 µs | 12.19 µs |
| heap allocations | 94.76 | 100.86 | 80.02 | 67.14 |
| bytes copied out | 1,737 | 1,851 | | |
| allocations per byte | 0.0546 | 0.0545 | | |
| IRQ-mask stretches | 201.97 | 214.46 | 239.60 | 214.12 |
| `sync` locks, mount-table, probes | 2.38, 0, 0 | 2.45, 0, 0 | 33.73, 28.79, 26.69 | 33.75, 28.79, 26.71 |

- **The per-call work did not rise, so no PR is named.** getdents64's work per byte copied out is the same at both commits; the per-call figures differ only because the clean subsets differ in size. openat's allocations fell by 12.9 per call, #3491's namei work. The checkpoint hooks #3498 added to the heap and the node cache return on one atomic load while no funded checkpoint runs, and `DEFERRED_ADMISSION` is false.
- **The row.** This pair's main half has walk at 2.231 ms (range 1.93 to 2.49), against line 709's 2.12 and line 736's 2.50. Fix 1's walk prediction (1.656 → 1.64) comes from this count: about 111 directory opens per walk at 0.25 µs each, about 1% of the row.
- **For lane S's S2 (readdir allocations).** A getdents64 call makes about 95 heap allocations, about 1.75 per entry, and opens about 200 IRQ-mask stretches.

## 21. S2 directory enumeration allocations (December 3)

### Baseline census

`s2readdir-profile-main-20261203` ran the standard warmed `disk.walk` workload at
`7dd1f7e7e` with a scratch ARM64 `profile` kernel. The census starts with the
first `O_DIRECTORY` open of the walk's target and ends at the loop's final
clock read. It charges heap requests and IRQ-mask openings to that thread
outside interrupt context, including allocation work in retried passes. It
keeps fixed-size records during the capture and emits them at stop. The
instrumented receipt reports 10,000 files in 2.761 ms. That receipt is for
attribution. The forecast uses the uninstrumented comparison below.

| Timed operation | Calls | Heap requests, total / per call | IRQ-mask openings, total / per call |
|---|---:|---:|---:|
| Directory openat | 106 | 1,060 / 10.00 | 8,237 / 77.71 |
| getdents64 | 212 | 22,293 / 105.16 | 47,663 / 224.83 |
| Directory close | 106 | 0 / 0.00 | 636 / 6.00 |

Each directory had one nonempty 8,192-byte request and one EOF request. The
positive replies delivered 10,317 entries including dots and copied 408,440
bytes to user space. Across the 212 calls that is 48.67 entries and 1,926.60
copied bytes per call. Positive replies averaged 97.33 entries and 3,853.21
bytes; the largest was 4,048 bytes. Successive records agreed on the resume
cookie in 106 of 106 directories. The 428-call figure reported with S1 includes
calls elsewhere in the profiled case; the timed S2 loop has 212.

| getdents64 allocation site | Requests / call | Requests / sample | Requested sizes in bytes |
|---|---:|---:|---|
| Single-key DIR_INDEX decode via `dir_records` | 47.67 | 10,105 | 160 each |
| Owned DIR_INDEX names | 47.67 | 10,105 | 4–15, of which 10,000 are 15 |
| Reply packing Vec | 4.41 | 935 | 24–6,144 |
| BreenFS pass batch Vec | 2.92 | 618 | 192–6,144 |
| Other Vec storage on the directory metadata path | 1.50 | 318 | 128 each |
| Retained-open dot names | 1.00 | 212 | 1 and 2 |

Directory open uses two descriptor allocations (56 and 80 bytes), four
further new Vec allocations (96, pathname length 116–146, 224 and 256 bytes
in this fixture), and four Vec resizes (192, 384, 448 and 896 bytes). The
remaining open allocations converge on `RawVec::finish_grow` in the link
register capture. The per-call CSV and complete site/size histogram are in
`~/Library/Caches/fastr-rollout/2026-12-03/s2readdir/census/`, alongside
`census.patch` and `census-summary.txt` one level up.

### Ranked fixes and forecast

The reference is S1's plain main half, 2.231 ms against 1.447 ms (1.542×).
Allow about 30 ns for a small allocate/free pair, including its existing IRQ
bookkeeping. This is a forecast assumption. The profile counts work and
puts allocator code in the listing's kernel samples, with too few samples
to establish a per-allocation service time.

1. **Decode exactly one DIR_INDEX record directly.** Format v1 gives the
   cookie key exactly one record. Decode that directly in both the
   transaction and published namespace visitors. Keep the variable-count
   `DIR_ENTRY` collision-bucket decoder. Expect 10,105 fewer heap requests
   per sample (47.67 per call), about 0.30 ms, for **walk 1.54× → 1.33×**.
2. **Grow syscall reply staging to one bounded page after a small buffer fills.** Keep initial lazy growth. When a
   growth would cross the small-buffer threshold, try a 4 KiB reservation
   bounded by the caller's byte count. If that reservation fails, keep
   ordinary fallible growth. A 4 KiB reply can then avoid the remaining
   intermediate reallocations. A small reply or EOF keeps its small or empty
   allocation. Expect about 300 fewer resize requests (the 100 full-size
   directories each skip three grows) and fewer bytes moved as the Vec
   grows. Allow 0.03 ms for **walk 1.33× → 1.31×**.
3. **Combine owned names into a reply batch.** The 10,105 name allocations
   have the next large upside, up to another 0.30 ms (walk **1.31× → 1.10×**
   at the same unit cost). A batch whose names the sink can borrow would
   need a shared VFS representation change. Keep that option for the
   directory-view work. The 212 dot allocations and 618 batch-vector
   allocations save less, about 0.02 ms together at the small-allocation
   rate, and can be addressed with the representation.
4. **Directory opens.** At 1,060 allocations, even removing the 1,060
   measured open allocations would save only about 0.03 ms (0.02×) at the same unit
   cost. Leave opens to the pathname and retained-view work.

The timed disk create, stat, unlink, fsync and sequential paths do not
enumerate directories. Their setup and cleanup can enumerate. Cargo/rustc
rows can enumerate during the timed command. Earlier profiles show 2–6
getdents calls for the short rustc probes and 54–72 for the self-host
compiles. Their paid enumeration time is at most a few tens of microseconds
on the short probes and under 1 ms per long build in those profiles. Predict
no change at two decimal places for those rows, including the Cargo rows
whose directory counts were not isolated. `disk.walk` is the named timing
forecast. Evaluate the 35 rows against their own Linux halves.

Keep cookie order, the byte ABI, the mount-pass retry boundary, and the
single copy after the pass completes. Check the allocation budget on a
fixed warm directory and on reply staging, then boot the three suites in
one session. The decoder change covers the existing exact and staged
visitors. The staging change belongs to the ordinary open-directory
getdents64 path. Neither requires the shared directory-view interface in
the original D6 proposal.

### S2 results

The check commit `ba6899f78` failed on 1,210 allocation requests for a warm
600-entry BreenFS call against a budget of 616, and eight requests for a
4,000-byte syscall reply against a budget of five. Both checks passed with
`5432b05be`, including entry names, resume cookies and packed reply bytes.
The x86-64 release validation build passed. The ARM64 production
builds reported the pinned Rust `core` future-incompatibility advisory seen
on the baseline. The BreenFS host harness reported its three baseline
`path_cache` warnings on both the check and fix.

The standard ARM64 QEMU acceptance boot at `580d88587` passed filesystem
28/28, directories 117/117 and files-io 219/219, with memory reclaim PASS
in each. The filesystem's stopped-image orphan check and the five
files-io raw disk checks passed. The acceptance revision differs from the
measured fix only in the staging comment.

The frozen pair ran `s2readdir-before-20261203` at `27cf9212c` at load
2.97/5.95 and `s2readdir-after-20261203` at `5432b05be` at 3.62/5.12.
The runner recorded both Breenix/Linux halves in Vigil. The geometric
mean of the 35 paired ratios was 1.3020× → 1.2977×.

| Row | Measured before | Predicted after | Measured after |
|---|---:|---:|---:|
| `disk.walk` | 1.733× | 1.31× | 1.625× |

Breenix's walk median fell from 2.108 to 1.984 ms (5.9%). Linux ran at
1.216 and 1.221 ms. The paired improvement delivered 39.4% of the
planned log drop from the forecast's 1.542× reference, a MISS under
DEV-123(4).

The warmed miss profile `s2readdir-miss-20261203` at `5432b05be` enumerated
10,000 files. The clean-call counters attributed 22,209 heap requests and
766,688 bytes to 412 getdents64 calls, or 0.0290 requests per copied byte
against S1's previous 0.0545. The profile recorded 49,482 IRQ-mask openings
in those calls (120.1 per call). Across the full case, 428 getdents64 calls
took 3.76 ms (8.80 µs mean), versus 4.36 ms (10.2 µs) in the instrumented
S2 baseline. The 14 getdents64 kernel PCs place five in the allocator,
five in the directory traversal and pass, two in record/name decoding,
one in reply packing and one in IRQ handling. Remaining name ownership
and tree/pass traversal account for more of the listing than reply
packing in this sample. The small PC sample gives attribution at the
function-group level.

#### Timing gate

- `compile.bcc` and `compile.bld` had disjoint Breenix ranges with raw
  median rises of 1.40% and 2.16%. Their Linux medians rose 1.69% and
  2.48%. Their paired ratios improved from 1.9681 to 1.9625 and from
  1.5032 to 1.4984. The bcc row has one sample in each half.
- Absolute-path fork/exec, sequential file I/O, the in-memory AES rows
  and noninteractive SSH `true` reach different paths from these edits
  (DEV-114(1)). The raw rises were +8.58% for fork/exec, +4.01% for
  sequential read and below 1% for each AES row and SSH round trip. The
  sequential-write ratio widened as Linux's median fell 14.42%.
- `network.scp-download` rose 13.22% in Breenix with a 20.8% baseline
  spread and overlapping paired ranges. A literal transfer's open/read
  path has no directory enumeration. A relative SFTP REALPATH can still
  reach the decoder via getcwd and `parent_name`. In that path the change
  removes a temporary vector per cookie and the production warm-readdir
  allocation check bounds the retained work, with the same entries and
  cookies. This clears the noisy row by deterministic work under
  DEV-187(5). A coordinator ledger ruling is required before merge.

The 35-row comparison, profile links and acceptance logs are in
`~/Library/Caches/fastr-rollout/2026-12-03/s2readdir/`.

## 22. S1 fix 2: one mount-table read per cached stat (lane P, December 3)

DEV-218(3a). Section 20's fix 2, written before the code. The base is S1's after half (statfixed-after-20261203, at 570497df0): disk.stat 2.837, with Breenix 16.79 ms and Linux 5.92 ms per 10,000 stats (1.679 µs and 0.592 µs per stat).

### What a cache-only stat asks the mount table today

`namei::cached_stat_from` takes the global `MOUNT_TABLE` lock and scans the table once for each of these:

- the namespace root, twice (`Mount::root()` is `find_mount("/")`, then `root_inode`);
- the root filesystem (`mount::filesystem`), once;
- each component's virtual-cover question (`mount::virtual_cover`);
- each directory component's cover question (`mount::enter`).

That is 3, plus 2 per directory component, plus 1 for the terminal file: 2n + 2 for an n-component path to a file. S1's profile counted 22.93 per clean newfstatat over 10,011 calls (section 20). The answers matter only inside the root mount: the cache-only walk returns no answer at the first component that crosses a mount, and newfstatat then takes the full walk (`metadata::resolve_stat_at`).

### The change

- `mount::root_view()` takes the table once. Under that one acquisition it reads the namespace root, its root inode, a strong reference to its filesystem, the path cache's topology generation, and a copy of the crossings inside the root mount:
  - the inode of each directory a mount covers (`cover == Some((root, ino))`);
  - the parent inode and final name of each virtual cover whose parent is in the root mount.
- The copy lives in fixed arrays on the stack, so the stat path makes no new heap allocation. If the root mount holds more crossings than the arrays, or a virtual cover's name is longer than its slot, the view records that it is incomplete, and the walk asks the live table for each component as main does.
- `cached_stat_from` checks each component against the view instead of the table, in the same order, and compares the topology read under the view's acquisition at the end.

### Contracts kept

- **A racing mount or unmount gives the old answer or the new one, not a mix.** The five table changes that add, remove or rebind an entry (`register`, `register_with`, `mount`, `bind_home_if_unmounted`, `unmount` in `kernel/src/fs/vfs/mount.rs`) call `path_cache::topology_changed` while they hold the table. The view reads the topology under the same acquisition, so the copy and the generation describe one table state. A change after the acquisition advances the generation, the closing comparison fails, and newfstatat takes main's full walk on the new table. Without a change, each component was checked against the one table the answer came from. Main checks each component against the table as it is at that moment, and relies on the same closing comparison.
- **No freed mount.** The view holds the root filesystem by `Arc`, as main's `mount::filesystem` does, and holds no reference into the table.
- **Crossing a mount point switches filesystems as main does.** For the root mount, `enter((root, ino))` finds an entry exactly when `ino` is in the copied covers, and `virtual_cover((root, parent), name)` finds one exactly when `(parent, name)` is in the copied virtual covers (`MountTable::enter` and `mount::virtual_cover` are those two scans). The walk stops at the same component as on main, and the full walk does the crossing.
- **Results are byte-identical.** On an unchanged table the function returns the same `(mount, attrs)`, or no answer, for a given path and cache state, and makes the same path-cache calls in the same order, so the cache's counters and the `struct stat` bytes are as on main.

### Work-count oracle (check first)

`vfs-host-tests` counts mount-table acquisitions per thread (a `cfg(test)` count in `mount.rs`'s `mount_table()`). The check warms an 11-component path to a file on a root BreenFS that also has `/dev` and `/proc` virtual mounts and a cover elsewhere in the root mount, then counts one `cached_stat_from`. Main takes 2 × 11 + 2 = 24; the fix takes 1. Two more checks guard the contracts:
- a mount, and then an unmount, made from inside the walk (the path cache's attribute-probe hook) make the cache-only stat return no answer;
- a covered directory and a virtual cover on the path still make it return no answer, so the full walk crosses.

### Forecast

- **Per stat.** Section 20's unit costs: a virtual-cover probe 7.7 ns, a cover probe 7.2 ns, the namespace root 14.0 ns. For bbench's path the fix removes 21 of 22 probe-sized acquisitions, about 0.16 µs, and adds one table scan to build the copy plus a short array check per component, about 0.03 µs. Net about 0.13 µs per stat.
- **disk.stat 2.837 → 2.65** (1.679 → about 1.55 µs per stat; the unit costs put the result between 2.62 and 2.65, and 2.65 is the bar).
- **disk.walk 1.404 → 1.40.** The timed walk makes about 11 newfstatat calls per sample (section 20), about 1.4 µs of 2.1 ms.
- **disk.create 5.557 and disk.unlink 6.365: not reached.** openat and unlinkat resolve through the full walk, not `cached_stat_from`, so their mount-table reads are unchanged.
- **Compile rows: not reached at a resolvable size.** A process start stats a few hundred paths, under 0.1 ms in total.
- The remaining rows make no newfstatat call on their timed paths (`userland/bbench/src/io_work.rs` and `main.rs`).

### Measured (December 3)

The all-rows pair ran on detached trees under the bench-sitting lock (DEV-199(2)). Each half had its own Linux run, and both halves are recorded in Vigil:
- statmount-before-20261203 at origin/main 57faeef55, 7:14 to 7:40 AM ET, starting load 3.59 / 5.63;
- statmount-after-20261203 at 987c9abe8, 8:07 to 8:24 AM ET, starting load 3.18 / 5.74.
This pair's main half gives disk.stat a ratio of 3.039, where S1's after half gave 2.837. The miss test compares log drops, so it uses the forecast's own drop.

| Row | Ratio before | Predicted | Ratio after | Predicted log drop | Measured log drop | Result |
|---|---:|---:|---:|---:|---:|---|
| disk.stat | 3.039 | 2.837 → 2.65 | 2.350 | 0.068 | 0.257 | hit |
| disk.walk | 1.862 | 1.404 → 1.40 | 1.865 | 0.003 | −0.002 | miss by DEV-123(4); the profile shows the timed walk makes no newfstatat |
| disk.create | 6.969 | not reached | 5.952 | — | 0.158 | not reached |
| disk.unlink | 6.312 | not reached | 6.110 | — | 0.033 | not reached |

- **disk.stat:** the Breenix median went from 16.51 to 13.59 ms per 10,000 stats (−17.7%), while paired Linux rose 6.5%. The work count backs this: one mount-table acquisition per cached stat against 24 on main (the check in `tools/vfs-host-tests/tests/name_cache.rs`).
- **disk.walk, the miss.** The profile (`scripts/bench-qemu-arm64.sh profile --run statmount-miss-20261203 --cases disk.walk --warmup` at 987c9abe8) shows the forecast's premise was wrong.
  - The timed loop in `io_work.rs` `walk` is `fs::read_dir` and `DirEntry::file_type` over the case's directories. The type comes from getdents64's entry type, so the loop makes no newfstatat.
  - The whole profiled window (setup, the timed walk and cleanup) has 11 newfstatat calls. Section 20's "about 11 per sample" matches the window's count, not the timed loop's.
  - The window's time goes to its 10,247 openat calls (119.4 ms entry to exit), most of them the setup's file creates, and its 10,107 unlinkat calls (373.3 ms), the cleanup. The timed walk is the directory reads: 428 getdents64 calls in the window, at a mean of 11.8 µs, shared between the walk and the cleanup's directory removal. Half of them is about 2.5 ms, the size of the timed sample (2.47 ms). That is an estimate from the mean.
  - So the fix does not reach disk.walk. The row's paired Linux moved as Breenix did (+3.6% and +3.7%). Its cost is directory enumeration, which is section 21's S2 work and outside this lane.
  - One count for whoever takes create and unlink next: the window's `open.mount-lock` counter is 281,313 over 10,247 openat calls, about 27 mount-table acquisitions per openat. That is the same per-component pattern this change removes from the cached stat, on the full walk that openat uses.
  - Artifacts: `~/Library/Caches/fastr-rollout/2026-12-03/statmount/profile-miss/`.

Rows over DEV-82(2)'s bar (Breenix median worse by more than 3%, or worse with min-max ranges that do not overlap), each with its paired-ratio change (DEV-187(5)). The before-to-after diff touches only `namei::cached_stat_from`, `mount::root_view` and a `cfg(test)` count, and only `sys_newfstatat` (through `metadata::resolve_stat_at`) reaches `cached_stat_from`.

| Row | Breenix | Linux | Ratio | Within-half spread | Reached? |
|---|---:|---:|---:|---|---|
| disk.fsync | +15.2%, disjoint | +3.8% | 2.948 → 3.273 | 6%, 11% | no: the timed region is write_all and sync_all (`io_work.rs` `sync_latency`) |
| network.scp-download | +16.9% | −2.6% | 1.415 → 1.698 | 23%, 2% | no newfstatat in the timed copy; session start may stat a few paths |
| memory.driver-mmap | +6.2% | −13.4% | 5.366 → 6.579 | 18%, 43% | no: the timed region is one mmap of an open file |
| process.fork-exec | +5.6% | +1.9% | 0.505 → 0.523 | 12%, 13% | no: fork, execv, _exit and waitpid (`bu-sys` `fork_exec_wait`) |
| ssh.hmac-sha256-oz | +4.9% | −1.7% | 0.990 → 1.058 | 3%, 7% | no: an in-guest HMAC computation |
| compile.bmake | +3.9% | −1.6% | 1.435 → 1.515 | 3%, 7% | yes, through the stats its tools make |
| disk.unlink | +3.9% | +7.3% | 6.312 → 6.110 | 7%, 7% | no: unlinkat takes the full walk |
| disk.walk | +3.7% | +3.6% | 1.862 → 1.865 | 24%, 29% | no: the timed walk makes no newfstatat (profile above) |
| network.tcp-guest-to-host | +3.7% | +2.0% | 1.021 → 1.039 | 1%, 6% | no: socket writes |
| compile.bcc | +2.4%, disjoint (one sample per half) | +4.8% | 1.918 → 1.874 | — | yes, through the stats its tools make |

- Rows the change does not reach run the same code in both halves (DEV-114(1)).
- For the reached rows (bmake and bcc), the deterministic count settles the work (DEV-187(5)). A cached stat makes 1 mount-table acquisition, against main's 2n + 2, plus one scan of the table to fill the view. A stat the cache cannot answer runs main's full walk, after that one acquisition. bmake's ranges overlap. bcc has one sample per half, so its ranges cannot overlap, and its paired ratio fell from 1.918 to 1.874. The standard boot registers two root-level virtual mounts (/dev and /proc; /dev/pts is under /dev), within the view's 8 slots, so the view is complete there.
- **compile.bmake, the work count (DEV-187(2)).** bmake is the one reached row over the bar whose spread is under three times the bar, so its stat work was counted on the rig.
  - One profiled bmake sample ran at main (57faeef55) and one at the head (987c9abe8): `scripts/bench-qemu-arm64.sh profile --run statmount-bmake-{before,after}-20261203 --cases compile.bmake --warmup`.

  | bmake, one profiled sample | main | head |
  |---|---:|---:|
  | newfstatat calls | 1,644 | 1,644 |
  | newfstatat time, entry to exit | 3.70 ms | 3.72 ms |
  | mount-table acquisitions inside newfstatat (`nfs.mount-lock`) | 26,049 | 5,668 |
  | `stat.resolve` total | 1.040 ms | 0.936 ms |
  | profiled sample | 5.098 s | 5.111 s |

  - The change cuts bmake's stat-path mount-table work by 78%. Its 1,644 newfstatat calls take about 3.7 ms of a 5 s row, so the pair's +197 ms median rise cannot come from the stat path. The two profiled samples differ by 0.3%.
  - Artifacts: `profile-bmake-before/` and `profile-bmake-after/` beside `profile-miss/`.
- disk.fsync's disjoint +15.2% is the largest move.
  - DEV-114(1) records the same row moving 22.5% in #3389's pair, on code that change did not reach. DEV-114(2) records it as a row too noisy at 5 samples to judge 5 to 20% moves.
  - Its after half's spread (11%) is more than three times the 3% bar, so DEV-187(5) decides it by the work its path does. The timed write and fsync syscalls call neither of the 2 functions this change edits (`cached_stat_from`, reached only from `sys_newfstatat`, and `root_view`).
  - I read it as cleared by DEV-114(1) and DEV-187(5); the merge is left to a coordinator line.
- The geometric mean over 35 rows went from 1.272 to 1.286.

## 23. S1 fix 3: preemption-count updates without IRQ masking (design note, lane P, December 3)

DEV-218(3b), under DEV-39(2). This is a design note only; no kernel code changes with it. The coordinator rules on the design before any code. Sources: our own code at origin/main 080f49e2d, the Arm Architecture Reference Manual for A-profile (DDI 0487; chapter D1, the AArch64 exception model), the Intel SDM Vol. 3A (chapter 6, "Interrupt and Exception Handling"), and Bershad, Redell and Ellis, "Fast Mutual Exclusion for Uniprocessors" (ASPLOS V, 1992), which introduced restartable atomic sequences.

### 23.1 Where the count lives today, and why ARM64 masks

- **One 32-bit word per CPU on both architectures.** It is `PerCpuData::preempt_count` at offset 32 (`per_cpu_aarch64.rs:30`; x86 reads and writes `gs:[32]`). Its fields (`aarch64/constants.rs:195-229`, matched on x86) are preemption depth in bits 0-7, softirq serving and bottom-half disable in bits 8-15, hard-IRQ nesting from bit 16, NMI at bit 26 and `PREEMPT_ACTIVE` at bit 28. E9 §5.2 plans a new layout for the same single word, and this note works with either. A CPU writes only its own word. Remote code reads it only for diagnostics (`per_cpu_aarch64::preempt_count_snapshot`, `task/cpu_progress.rs:99`, `x86_64/nmi_report.rs:43`).
- **No thread carries a count.** A thread switches out with depth 0 on the CPU's word, and its levels are tracked elsewhere:
  - the park contract releases the thread's baseline levels before the switch and retakes them after it (`park_core.rs:526-536`);
  - the interrupt-return check switches only when the whole guard mask is clear (`aarch64/context_switch.rs:5377`; x86 `interrupts/context_switch.rs:199-201`);
  - the exiting thread balances its syscall brake with interrupts masked before its last switch (`aarch64/context_switch.rs:6136-6139`).
  So the word's depth field is the running thread's depth. This note keeps that invariant. <!-- claim-lint:ok: the switch paths are kernel/src/task/park_core.rs:526-536, kernel/src/arch_impl/aarch64/context_switch.rs:5377 and :6136-6139, read at 080f49e2d. -->
- **x86-64 updates without masking.** Each update is one instruction with a GS-relative memory operand: `add dword ptr gs:[32], 1` for disable, `sub` for enable, and `or`, `and` or `add` for `PREEMPT_ACTIVE`, IRQ, NMI and softirq entry (`x86_64/percpu.rs:105-125`, `:290-340`, `:687`, `:713`). The SDM's interrupt chapter has interrupts taken between instructions, and a migration needs an interrupt, so the address and the store come from one CPU. `per_cpu::preempt_enable`'s underflow check reads the word before the `sub` (`per_cpu.rs:1075-1095`). Between the two the depth is at least 1, so no preemption can fall there, and an interrupt there leaves the word as it found it. The one mask on this path is `run_pending_softirqs` (`per_cpu.rs:786-797`), which masks only when the count is 0 and softirq work is pending.
- **ARM64 masks around every update.** `update_preempt_count` (`aarch64/percpu.rs:378-391`) does `mrs daif`, `msr daifset, #3`, reads `TPIDR_EL1`, loads the word, stores the new value, and restores DAIF. The doc comment on that function gives the reason. `TPIDR_EL1` names the CPU only while the thread stays on it. If an interrupt switched the thread out between the `mrs` and the store, the thread would resume on another CPU and store into the CPU it left (#1075; fixed in 78fc21af by this mask). Every ARM64 count update goes through it: `preempt_disable`, `preempt_enable`, `bh_disable`, `bh_enable` (`:457-494`), `irq_enter`, `irq_exit`, `set_preempt_active` and `clear_preempt_active` (`:647-671`), and the softirq and NMI entries (`:815-846`). So each update opens one masked stretch, and a pair opens two. The profile instrument counts one stretch for each `irq_mask_account::opened()` call (`irq_mask_account.rs:239-244`). E9 §5.2's "CPU-local updates" bullet (ruled under DEV-41(2)) prescribes this bracket. <!-- claim-lint:ok: kernel/src/arch_impl/aarch64/percpu.rs:378-391 is the one update function; its callers are the ones this paragraph lists. -->
- **Reads are not protected on ARM64.** `preempt_count()` (`aarch64/percpu.rs:448-453`) is the same `mrs TPIDR_EL1` followed by a separate load, with no mask. At depth 0 with interrupts enabled, a migration between the two returns the old CPU's word. Two readers are reachable there:
  - `park::depth()` (`task/park.rs:84`), which `park_core::classify` compares with the baseline of a baseline-0 kernel thread;
  - `kmem::KernelCpu::in_interrupt` (`memory/kmem.rs:242`), which the allocator front reads on each request.
  Such a read can return another thread's depth or interrupt nesting. That is a latent defect found in this reading; no capture shows it.

### 23.2 The callers

| Caller | Context | Updates per use | Where |
|---|---|---:|---|
| Syscall brake: entry disable and final enable | thread, IRQs enabled | 2 per syscall | `aarch64/syscall_entry.rs:100`, `:293`; x86 `syscall/handler.rs:188`, `:627` |
| Preemptible class: custody lower and `return_braked` raise | thread, IRQs enabled | 2 more per preemptible syscall (getpid) | `park_core.rs:811-817`, `:845-850` |
| `sync::SpinLock` raise and lower; `IrqSpinLock` raise inside its mask | thread or IRQ | 2 per lock | `sync/mod.rs:117-133` |
| Park: release before sleep, retake after; `Braked`, `without_braked` | thread | 2 per baseline level per sleep | `park_core.rs:526-536`; `park.rs:377-400` |
| Other direct pairs (futex, fs, breenfs `preemption_point`) | thread | 2 | `syscall/futex.rs:884-887`, `:1065-1068`, `:1442-1445`; `syscall/fs.rs:3429-3432`; `syscall/handlers.rs:955-958`; `fs/breenfs/preempt.rs:12-14` |
| IRQ entry and exit (`irq_enter`, `irq_exit`) | handler, IRQs masked | 2 per IRQ | `aarch64/exception.rs:2735`, `:2773` |
| Softirq and NMI entry and exit; `bh_disable`, `bh_enable` | handler or thread | 2 | `aarch64/percpu.rs:482-494`, `:815-846` |
| `PREEMPT_ACTIVE` in Rust (handoff), in assembly (syscall entry and return) | IRQs masked | 1 each | `aarch64/context_switch.rs:4663`, `:6029-6032`; `syscall_entry.S:181-185`, `:267-271` |
| Scheduler entry and the interrupt-return check read the word | IRQs masked | 0 (reads) | `aarch64/context_switch.rs:988`, `:5286`, `:5377`; x86 `interrupts/context_switch.rs:199` |
| Park admission and the allocator front read it | thread, possibly depth 0 | 0 (reads) | `park.rs:84`, `kmem.rs:242` |

### 23.3 Where the stretches per call come from

The S1 and S2 profiles counted IRQ-mask openings per clean call inside the profiler's syscall scope, which starts after the entry's `preempt_disable` and ends before the final `preempt_enable`. Attribution from the code reading:

| Per clean call | Openings counted | Count updates (this note) | Slab layer | Other |
|---|---:|---:|---:|---:|
| newfstatat (section 20, S1 main) | 53.46 | 45.96 (22.98 pairs) | about 3.4 (1.72 requests, each a take and a give) | about 4 (IRQ-masked locks such as the process manager's) |
| getpid (section 20) | 3.00 | 2 (custody lower, return raise) | 0 | 1 |
| getdents64 at 7dd1f7e7e (section 21 census) | 224.83 | about 7 (2.45 lock pairs, plus entry and exit) | about 210 (105.16 requests) | about 8 |
| getdents64 after S2 (section 21) | 120.1 | about 7 | about 108 (53.9 requests) | about 5 |

- **The brief's 23 per stat** are S1's 22.98 preempt pairs. Each pair is two updates and so two masked stretches, which gives 45.96 of stat's 53.46. The entry's disable and the final enable add two more outside the scope.
- **The roughly 200 per getdents64 are mostly the slab layer, a different mechanism.** `KernelSmall::take` and `KernelSmall::give` wrap each magazine operation in `arch_without_interrupts` (`memory/kmem.rs:338`, `:351`). The per-CPU magazine lock (`magazine.rs:306`, the slab's own spin lock) does not raise the preemption depth. The mask serves two purposes:
  - it pins the CPU between `named_cpu()` and the magazine access;
  - it keeps an allocation made in interrupt context on the same CPU from re-entering that CPU's magazine lock.
  The census's ratio holds this up. 224.83 openings per call against 105.16 requests before S2, and 120.1 against 53.9 after it, are both about two openings per request plus a remainder of 5 to 15. S2's allocation cuts already removed about half of them.
- **What this fix removes per call:** stat about 48 (46 in scope, 2 at entry and exit), getpid 4 (2 in scope, 2 at entry and exit), getdents64 about 7 of about 122. The slab's openings stay; section 23.9 says what removing them would need.

### 23.4 The design: keep the word per CPU, make each ARM64 update a restartable sequence

**Where the count lives: per CPU, unchanged, on both architectures.** The word, its layout, its offset and the `PerCpuOps` interface stay. What changes on ARM64 is how an update excludes interrupts and migration. It stops masking. Instead it runs as a restartable sequence that the interrupt path rewinds.

- **Two out-of-line routines, one for updates and one for reads, in `global_asm!` in `arch_impl/aarch64/percpu.rs`.**
  - `breenix_preempt_update(add: w0, keep: w1) -> old: w0` stores `(old & keep) + add`. One routine covers the three kinds of update:
    - an add or subtract of a field's unit (`keep` = `!0`);
    - setting `PREEMPT_ACTIVE` (`keep` without the bit, `add` the bit);
    - clearing it (`keep` without the bit, `add` 0).

    ```
    breenix_preempt_update:         // window start
        mrs  x9, tpidr_el1
        cbz  x9, 1f                 // per-CPU data not set up: no store, as today
        add  x9, x9, #32            // PERCPU_PREEMPT_COUNT_OFFSET
        ldr  w10, [x9]
        and  w11, w10, w1
        add  w11, w11, w0
    breenix_preempt_update_commit:  // window end, inclusive
        stlr w11, [x9]
        mov  w0, w10
        ret
    1:  mov  w0, wzr
        ret
    ```

  - `breenix_preempt_read() -> w0` is the same shape. Its commit instruction is the `ldr`, and it has no store.
  - The window runs from the routine's first instruction through its commit instruction. Its one store is the commit. Its instructions cannot raise a synchronous exception: they are an `mrs` of `TPIDR_EL1` at EL1, register arithmetic, and a load and store to this CPU's per-CPU block, which is mapped before the first update. <!-- claim-lint:ok: the instruction list is the code block above. -->
  - `stlr` keeps the release ordering `preempt_enable` has today (`Ordering::Release` at `aarch64/percpu.rs:469-475`) for each update. It needs only the base instruction set, not LSE. This is a detail choice under DEV-39(2): one routine instead of a relaxed and a release variant, so there is one window.
  - Callers use `asm!("bl breenix_preempt_update", ...)`. The call clobbers x9, x10, x11 and x30 and is not `nomem`, so it is also the compiler barrier the `compiler_fence` pairs give today.
- **The rewind.** `handle_irq` (`aarch64/exception.rs:2710`) is where IRQ and FIQ from EL1 arrive. Both vectors branch to `irq_handler`, which calls `handle_irq` before any switch decision (`boot.S:276-294`, `:724-749`). Its first statement becomes:
  - for a frame taken from EL1 (SPSR.M not EL0t) whose ELR lies in a window `[start, commit]`, set `frame.elr = start`;
  - otherwise leave the frame unchanged.
  The decision is a pure function, `preempt_window::restart_point(elr, windows) -> elr`, in a new dependency-free file `kernel/src/arch_impl/aarch64/preempt_window.rs`. The kernel passes the routines' link addresses. The kernel test in section 23.7(2) drives the rewind through `handle_irq` itself. `irq_handler`'s return takes ELR from the frame (`boot.S:859-860`, after the RESUME_PC arms), and a switch saves the frame's ELR into the thread's context, so the rewound address is the one that resumes. SError from EL1 goes to `unhandled_exception` and does not return.
- **Callers:**
  - `preempt_disable`, `preempt_enable`, `bh_disable`, `bh_enable`, the softirq and NMI entries and `set` or `clear_preempt_active` call `breenix_preempt_update` with their field's unit, or with the `PREEMPT_ACTIVE` keep and add values.
  - `irq_enter` and `irq_exit` run with interrupts masked. They can use the same routine, which cannot be interrupted there, or a plain load and store with a `debug_assert` that DAIF.I is set. The note recommends the routine, so there is one update path.
  - `preempt_count()` calls `breenix_preempt_read`.
  - `update_preempt_count` and its two DAIF writes go away.
  - The `profile` tally `TALLY_PREEMPT` stays in `preempt_disable`.
- **x86-64: no change.** Its updates already open no masked stretch (section 23.1).

### 23.5 Why an interrupt or a preemption between the read and the write cannot corrupt the count

**ARM64.**
1. *Precise asynchronous exceptions.* IRQ and FIQ are taken on an instruction boundary. ELR_EL1 then holds the address of the first instruction that did not complete (Arm ARM D1, the preferred return address of an asynchronous exception). If ELR names an instruction in `[start, commit]`, the commit has not executed and the routine has made no store.
2. *Rewind before the switch decision.* IRQ and FIQ taken from EL1 both enter `irq_handler`, which runs `handle_irq` before `check_need_resched_and_switch_arm64` reads the frame (`boot.S:276-294`, `:724-749`). So an interrupted window resumes at `start`, on whichever CPU the thread next runs. It then re-reads `TPIDR_EL1` and the word there.
3. *So the routine reaches its commit only after running `start` to `commit` with no exception taken.* Those instructions ran on one CPU, with no other code between them on that CPU. The word has a single writer, its own CPU, so no other agent changed it between the load and the store. The read, the computation and the store are therefore one update of the word of the CPU that executes the store.
4. *Migration between reading the CPU and the write.* A migration needs a switch. A switch inside the window needs an asynchronous exception, because the window makes no call, and that exception rewinds the window by step 2. A switch before `start` or after `commit` is outside the update. So the `TPIDR_EL1` the store uses is the executing CPU's. This is #1075's interleaving, closed without the mask.
5. *An interrupt that does not switch.* The rewind repeats at most six instructions. The handler's own updates (IRQ entry and exit, lock pairs) are balanced before it returns, so the restarted read sees the word the thread left, and the result matches what the uninterrupted routine would have stored.
6. *Nesting from interrupt context.* A handler's update can itself be interrupted. That happens in `handle_irq`'s split-EOI window (`exception.rs:2745-2765`), which re-enables interrupts while the outer interrupt stays active. The nested interrupt's `handle_irq` rewinds the outer handler's frame by the same rule, so the outer update restarts. FIQ takes the same entry, so a FIQ-delivered interrupt, which VMware uses, gets the same rewind. Updates made with interrupts masked (scheduler handoff, `irq_enter`, the masked part of `schedule_terminated_from_exit`) cannot be interrupted and do not restart.
7. *Reads.* `breenix_preempt_read` commits at its load. A value it returns is the word of the CPU the thread was running on when the load executed. By the invariant in section 23.1, that word's depth field is the thread's own depth. A migration after the load does not change the thread's depth, so the value stays true for the thread. This closes the latent read hazard in section 23.1.
8. *Progress.* A window is at most seven instructions. A restart needs an interrupt inside it, so the routine finishes unless interrupts arrive faster than it runs. The timer's period is 1 ms.

**x86-64.** Each update is a single instruction, and interrupts and NMIs are delivered between instructions (SDM Vol. 3A, chapter 6). A migration needs an interrupt, so it cannot fall between forming the GS-relative address and the store. A handler's updates, NMI's included, are balanced before it returns. No `lock` prefix is needed, because no other processor writes the word.

### 23.6 Effect on each caller

- **Syscall brake.** Unchanged in meaning. The entry disable, the final enable and the preemptible class's lower and raise each cost one routine call instead of a masked update. `schedule_terminated_from_exit` still masks first and then enables (`context_switch.rs:6136-6139`). That ordering exists for the stack pivot, not for the count, and it stays.
- **Scheduler entry** (`schedule_from_kernel`, the dispatch lock, `can_dispatch_here`). Their reads go through `breenix_preempt_read`, and their decisions are unchanged. They take no count update across the pivot: the run-queue lock counts in `SCHEDULER_HELD`, not in the word (`scheduler/rq.rs:297-302`).
- **Interrupt-return preemption check.** `check_need_resched_and_switch_arm64` reads the word with interrupts masked and switches only when the guard mask is clear (`:5286`, `:5377`). Unchanged. The one new step is the rewind at the top of `handle_irq`, which happens before this check. A thread switched out mid-update therefore resumes at the start of its window, not after the stale load.
- **Spin locks.** `SpinLock` acquire and release each cost one call instead of a masked update. `IrqSpinLock` still masks for its section, because that is its purpose. Its raise, inside the mask, cannot restart.
- **Park.** `release_for_sleep` and `retake_after_sleep` run with interrupts enabled. Both get cheaper, and the contract is unchanged. `park::depth()` reads through `breenix_preempt_read`, which removes the stale-CPU read from section 23.1.
- **Allocator front.** `KernelCpu::in_interrupt` reads through the routine. The slab's own masking is unchanged (section 23.9).
- **IRQ entry and exit, softirq, NMI.** Same arithmetic, with no DAIF writes.
- **Assembly `PREEMPT_ACTIVE`.** The plain `ldr`, `bic` or `orr`, and `str` in `syscall_entry.S` run with interrupts masked and stay as they are.
- **Testing-kernel interrupt accounting.** Count updates stop opening masked stretches, so the teardown gate's masked-since evidence (`irq_mask_account.rs`) no longer includes them. That gate can only fail a window as masked and cannot pass one, so fewer stretches cannot pass a window it would have failed.
- **x86-64.** No caller changes.

### 23.7 Check-first oracle plan (for the build PR)

Each check goes in its own commit ahead of the fix and runs once at the final head.

1. **Work count, red on main.** A host structure test, `tests/arm64_preempt_update_structure.rs`, reads `arch_impl/aarch64/percpu.rs` and checks three things:
   - the preemption-count update path (`preempt_disable`, `preempt_enable`, `bh_*`, `irq_*`, `softirq_*`, `nmi_*`, `*_preempt_active`) contains no `msr daif` or `msr daifset`;
   - `breenix_preempt_update`'s window holds exactly the modeled instruction list, with no store before the commit;
   - `handle_irq`'s first statement is the rewind.
   On main it fails: `update_preempt_count` has `msr daifset, #3` and `msr daif`, and `handle_irq` has no rewind. The guest confirms the count in the pair stage. One `profile` capture at the head is expected to show getpid's in-scope openings going from 3.00 to 1.00 and newfstatat's from 53.46 to about 7.5. The preempt pair's calibrated unit cost (`WORK_CAL_PREEMPT`) is expected to fall from 8.8 ns to 2 to 4 ns.
2. **Interleaving test through the production paths, a kernel test in the `testing` boot.** `kernel/src/task/preempt_window_oracle.rs`, registered in `test_framework`, follows `ret_zero_pc_oracle.rs`, which already works on EL1 interrupt frames.
   - **How an interrupt is placed at a chosen instruction.** A test thread T, pinned to CPU A, runs an assembly trampoline with DAIF masked. The trampoline:
     - loads the registers the routine's first k instructions leave (x9 to x11 from CPU A's `TPIDR_EL1` and word, x0 and x1 the arguments, x30 its own landing label);
     - writes `ELR_EL1` = the boundary's address and `SPSR_EL1` = EL1h with interrupts unmasked;
     - branches to the `curr_el_spx_irq` vector slot (`boot.S:276`).
     That reproduces an IRQ taken at that boundary (Arm ARM D1: entry writes ELR and SPSR and masks DAIF). Before branching, the test raises `SGI_RESCHEDULE` to CPU A, which stays pending behind the mask, and moves T's pin to CPU B with `scheduler::set_user_affinity`. From there everything is production code: `irq_handler`'s frame save, `handle_irq` and its first-statement rewind, the SGI's acknowledgement, `check_need_resched_and_switch_arm64`'s guard-mask decision, the switch's save of the frame's ELR, and T's resumption on B at that saved address. The rewind writes the frame, so `handle_irq`'s parameter becomes `*mut Aarch64ExceptionFrame`; it is `*const` today (`exception.rs:2710`).
   - **Partner thread.** A thread U on CPU A holds depth 1 from before T is switched out until T reports its result. So A's word differs from T's depth for as long as T could read or write it. Flags order the two threads, not timing.
   - **The cases.** Each runs at each boundary it lists, and each checks the CPU T resumed on, so an injection that did not happen fails rather than passing.
     - (R1) *Read, migration before commit:* `preempt_count()` from depth 0, interrupted after its `mrs`. It must return 0, T's depth, on B.
     - (U1) *Update, migration before commit:* `preempt_disable` from depth 0, interrupted at each boundary from `start` to `commit`. The word is still 0 there, so the switch is allowed. Afterwards B's word must be 1, A's must be U's depth, and no field may underflow.
     - (U2) *Blocked switch at nonzero depth:* `preempt_disable` from depth 0, interrupted after `commit` (the `mov` and the `ret`). The word is 1 and need_resched is set, so the guard mask must refuse the switch. T continues on A, and A's word is exactly U's depth plus 1. A second increment would show a rewind past the commit.
     - (U3) *Resumption after commit:* `preempt_enable` from depth 1, interrupted after `commit`. The word is 0, so the switch is allowed, and T resumes on B after its update. B's word must be 0, A's must be U's depth, and the returned old value must be 1.
   - **What is red on main, and what is not.** The check commit moves main's read into an out-of-line `breenix_preempt_read` with main's exact sequence (`mrs`, the null check, `ldr`; `percpu.rs:448-453`) and no window, so R1 has a boundary to inject at.
     - The extraction changes no instruction that runs. Main's `handle_irq` has no rewind.
     - So R1 is red on main through the production frame path: T loads A's word on B and returns U's depth, 1. That is the latent read hazard of section 23.1.
     - U1 to U3 are green on main, because main's real updater masks. Its only interruptible boundaries are its entry and its exit, so U1 to U3 run on main at those two boundaries, and both are correct there. For the update path, the structure test (1) carries the red.
     - U1 to U3 guard the replacement. R1's red-to-green shows that the rewind in `handle_irq` reaches the resumed frame. U1 to U3 check the update window's bounds through that same rewind: an off-by-one at either end turns U1 or U2 red.
   - **Not covered here: a nested interrupt in the split-EOI window** (section 23.5(6)). It takes the same `handle_irq` rewind on its own EL1 frame. The structure test pins that the rewind is the first statement. This test drives only thread-context updates.
   - *Deviation (DEV-39(2), test shape): this replaces the host instruction model first written here. That model's red on main came from an unmasked sequence main does not run, while main's real masked updater passed it (review of #3516).*
3. **Acceptance.** One standard ARM64 QEMU boot at the final head, then DEV-218(3)'s all-rows pair: this fix reaches each syscall's entry and exit. No x86 boot: x86 code is unchanged. The x86-64 and ARM64 builds must add no warnings (CLAUDE.md's warning rule).

### 23.8 Forecasts

The unit costs are section 20's in-guest ones. A masked update costs about 4.4 ns, half of the 8.8 ns pair. The routine is a call, an `mrs`, a branch, a load, three ALU instructions, a store-release, a move and a return, estimated at 1.0 to 2.5 ns. So each update saves 1.9 to 3.4 ns, 2.9 ns central. The base is the statmount after half (987c9abe8; main 080f49e2d carries the same kernel code for these paths).

| Row | Base ratio | Updates removed per operation | Saving per operation | Forecast ratio (range) |
|---|---:|---|---:|---:|
| disk.stat | 2.350 (1.359 µs per stat) | about 48 | 0.14 µs (0.09-0.16) | **2.11** (2.07-2.19) |
| process.getpid | 0.746 (80.5 ns per call) | 4 | 11.6 ns (7.6-13.6) | **0.64** (0.62-0.68) |
| disk.walk | 1.865 (2.401 ms per sample) | at most about 8,200 per sample (106 directory opens at up to 57.7, 212 getdents64 at about 7, 106 closes at up to 6) | 24 µs (16-28) | 1.85 (1.84-1.85): reached, below the row's 24-29% spreads |
| disk.create | 5.952 | up to about 80 per openat, plus close | about 0.26 µs of 25.6 µs | 5.89: reached, below its 20% spread in S1's pair |
| disk.unlink | 6.110 | up to about 80 per unlinkat | about 0.23 µs of 17.9 µs | 6.03: reached, below its 7% spread |

- **The other rows are reached as well**: each syscall saves two updates (four for a preemptible one), and each spin-lock pair saves two. The sizes are not forecast, because the counts per row are not known. For the rows above, the saving is under 1.5% of the operation, so the all-rows pair is not expected to resolve any row outside stat and getpid. A row more than 3% worse gets the DEV-82(2) reading.
- **x86-metal rows: no change**, because x86 code is unchanged.

### 23.9 The slab layer's stretches (not in this fix)

About 108 of getdents64's 120 openings after S2, and about 2 per heap request on each allocating path, come from `KernelSmall` masking around each magazine operation. Removing them changes the slab layer's per-CPU interface, which is a separate design under DEV-39(2). Two shapes fit:

- **Restartable magazine pop and push.** The pop's commit is the store of the round count, and the push writes the slot before its commit. Interrupt-context allocations on the same CPU are then safe through the same rewind. A remote drain (`Kmem::drain(cpu)`), which today takes the other CPU's magazine lock, would become a request the owner CPU carries out.
- **Interrupt-context allocations off the per-CPU magazines.** These would go to the depot or a per-CPU interrupt magazine. Thread-context operations would then need only pinning, which is cheap after this fix, plus the existing magazine lock. The cost moves to the network receive path, which allocates in softirq.

The rough size: about 108 openings × 2.9 ns ≈ 0.31 µs of getdents64's 8.8 µs, about 3% of disk.walk. That is not enough to rank above section 20's fix 4 or S2's own next item. The note asks for no ruling on it now.

### 23.10 Risks

1. **A switch-capable EL1 entry that skips the rewind would reintroduce #1075.** Today IRQ and FIQ share `irq_handler` → `handle_irq`, and SError does not return. The structure test in section 23.7(1) pins the rewind as `handle_irq`'s first statement. A future vector or a second asynchronous entry would have to call it too.
2. **The window must stay free of side effects before its commit.** A store, a call or a faulting access added inside it would repeat or lose work on restart. The structure test pins the window's exact instructions.
3. **This replaces a ruled bullet.** E9 §5.2 (DEV-41(2)) prescribes the DAIF bracket on ARM64. If the coordinator adopts this note, the build PR rewrites that bullet to describe the restartable sequence, and keeps the field layout and the `preempt::depth()` interface E9 names.
4. **Call overhead and the profile's PC attribution.** Each update becomes a `bl` to a routine that is not inlined. The estimate above includes the call. PC samples inside the routine are attributed to it and not to its caller. The profiler can attribute them through x30. If the profile shows the call matters, a later change can inline the windows and look them up in a table of windows; this note does not propose that.
5. **Platform behavior.** The design relies on precise IRQ and FIQ return addresses, which the Arm ARM specifies for asynchronous exceptions (DDI 0487, chapter D1). Parallels and VMware come in the catch-up, not this lane, and their acceptance boots cover them then. GDB is used only on TCG QEMU, and QEMU's gdbstub single-steps without a guest exception.
6. **The latent read hazard (section 23.1)** is fixed as a side effect. Park admission or the allocator front could have decided on another CPU's word. No capture shows that happening, so the fix is not credited with any measured failure.

### 23.11 Alternatives considered

- **Per-thread count, reached through the per-CPU current-thread pointer.** Finding the thread is the same `mrs TPIDR_EL1` followed by a load, with the same migration window, so it would need the rewind anyway. The interrupt-nesting fields would still be per CPU, so "may this CPU switch" would read two words. Each first-run path (new kthread, fork child, clone, exec) would also need an initial depth. More work and no gain.
- **Per-thread count, reached through a register the switch rewrites** (SP_EL0 as the current-thread pointer at EL1). This makes each exception entry and exit save and restore the user's SP_EL0, and changes the kernel code that reads `sp_el0` as the user stack pointer (71 non-comment lines in `kernel/src` name it). That is a larger ABI change than this fix needs. TPIDRRO_EL0 already carries the thread ID that user mode reads (`context_switch.rs:3357-3372`), and a kernel pointer there would be visible to user mode.
- **LSE atomics (`ldadd`).** These make the read-modify-write atomic against other CPUs. The hazard is a stale base address, not a lost update, so the problem stays.
- **Keep the mask.** This is the status quo. It costs about 0.14 µs per stat and about 12 ns per getpid on this rig.

### 23.12 Decision requested

Adopt section 23.4. The count stays per CPU, and ARM64 updates and reads become restartable sequences rewound at `handle_irq` entry, with no change on x86-64. Replace E9 §5.2's ARM64 "CPU-local updates" bullet with this design. Build it with the oracle plan in section 23.7. The slab layer's masking (section 23.9) stays out of scope until a separate note.

### 23.13 As built (lane P, December 3)

Ruling DEV-225(2) adopted section 23.4 as amended at ab6f4d0b. The build follows it. Deviations under DEV-39(2), each a detail:

- **The partner on B (test shape).** Besides U on A, the test holds a second partner, V, on CPU B at depth 1 from before the injection until U holds A. Without it, B could run T before U took A, so main's stale read would have returned 0 and passed. Flags order the three threads.
- **A's word is read by U, not by T (test shape).** T does not read A's word remotely, because an interrupt on A could raise it at that moment. U reads its own count before it releases, and the test requires exactly 1. A write from T's resumed window into A shows up there.
- **Threads pinned with `kthread_run_on_cpu` (test shape).** `kthread_run_on_cpu_for_test` keeps one test thread per CPU slot, so T and U, both on A, would overwrite each other. The production pin is a `CpuPin` that `set_user_affinity` can move to B.
- **U1 to U3 on a kernel without an update routine (test shape).** The test reads the update window from `percpu::preempt_update_window()`, which has no window until the fix. Without one, U1 runs at the entry of `preempt_disable` and U2 and U3 run after the update returns, the two boundaries main's masked update has. With the window, U1 also runs at its 7 interior boundaries and U2 and U3 at its 2 boundaries after the commit. The test file is the same in both commits.
- **`preempt_enable`'s underflow report before per-CPU setup (code detail).** The routine returns 0 when `TPIDR_EL1` is 0. There the masked closure did not run, so no underflow was reported. `preempt_enable` reports an underflow only when the per-CPU block is set up, so the boot-time behaviour is unchanged.
- **The rewind's windows are taken PC-relative (code detail).** The kernel is linked with the small code model, so `breenix_preempt_update as usize` is an `adrp` and `add`. The addresses are those of the alias the handler runs at, which is the alias of the code it interrupted.
- **The switch witness (test shape, review of #3520).** U is the first thread to run on A after T leaves it, so it reads the ELR the switch saved for T before taking depth 1. A migrating case fails unless that ELR lies between the boundary's window start and the boundary. Otherwise a switch deferred past the injection to a later interrupt let R1 run its read on A and pass on main's code. A hold by U that times out before T has its result also fails the case.
- **Deferred injections are injected again (test shape, review of #3520).** `check_need_resched_and_switch_arm64` clears `need_resched` and returns without a switch when `Dispatch::try_local` finds the CPU's dispatch lock busy, so an injected reschedule can go unswitched. The first boot with the witness showed it once, at U1 `update:6` (`cpu=1`, `switched_back=-1`). An injection the witness shows was not switched, whose values held, is reported `deferred`, and the boundary is injected again with new threads, up to 5 attempts. The case fails if no attempt is switched, and a wrong value fails it at once.
- **The witness also reads whether T had returned (test shape, #3568, DEV-39(2)).** U's read counts as the injected switch only while T had not yet returned to the landing (`task/preempt_window_witness.rs`), because a deferred injection leaves T on A, and a later switch inside a `preempt_count()` T calls after the landing is rewound to the read window's start, the ELR the injected switch saves; the ELR alone judged that later switch exercised and failed R1 at `read:1` with `cpu=1` and `switched_back=1`.
- **IRQ or FIQ (test shape, review of #3520).** T accepts `SGI_RESCHEDULE` pending as IRQ or FIQ (`ISR_EL1.I` or `.F`) and enters the matching vector slot, `VBAR_EL1 + 0x280` or `+ 0x300`. VMware Fusion delivers its GIC interrupts as Group 0 FIQ (`arch_impl/aarch64/cpu.rs`), and both slots branch to `irq_handler`.
- **Three CPUs (test shape, review of #3520).** The test needs CPUs 1 and 2 because `kernel_main` holds CPU 0 while the boot tests run. Main's ARM64 registry already has that requirement: `user_space_probe::probe_cpu` fails its tests without a third CPU. With fewer, the test fails and says so.

Check-first evidence:

- **Structure test** (`tests/arm64_preempt_update_structure.rs`, commit 6dda6e145): on the parent d0a094eb0 its 3 tree checks fail and its 3 fixture checks pass. The 12 updaters reach `update_preempt_count`'s DAIF writes, neither routine exists, and `handle_irq` takes `*const` and starts with the profile scope. At the fix its 6 of 6 checks pass.
- **Kernel test** (`preempt_window_oracle`, commit 69f3657e4, which moves main's read out of line with its 3 instructions and has no rewind): one targeted ARM64 QEMU boot-test run, 4 CPUs, at 9:58 AM ET on December 3. R1 failed at both boundaries before its commit: `[PREEMPT_WINDOW:case=R1:at=read:1:cpu=2:count=0:result=1:u_saw=1:verdict=FAIL]`, and the same at `read:2`. T resumed on CPU 2 and returned CPU 1's word, U's depth 1. U1 at the entry of `preempt_disable`, and U2 and U3 after the update returned, passed, because main's masked update has only those 2 boundaries.

Pair (DEV-218(3), DEV-123(3)-(4)): `s1fix3-before-20261203` at main 1f4be1f7f (10:38 to 11:14 AM ET) and `s1fix3-after-20261203` at f823e637e (11:14 to 11:19 AM ET). Each half had its own Linux run. Both trees were detached and frozen (DEV-199(2)), each half started at a 1-minute load at or below 9 (DEV-224; 7.90 and 4.82), and both halves are recorded in Vigil. The rig's own guest wait (load below 4, `userland/bbench/rig.py` in both trees) held the before half's Breenix guest until 11:11 AM ET.

| Row | Ratio before | Predicted (section 23.8) | Ratio after | Predicted drop (log) | Measured drop (log) | Verdict |
|---|---:|---:|---:|---:|---:|---|
| disk.stat | 2.978 | 2.11 (from 2.350) | 2.747 | 0.108 | 0.081 | hit (75%) |
| process.getpid | 0.758 | 0.64 (from 0.746) | 0.745 | 0.153 | 0.017 | MISS (11%) |
| disk.walk | 1.740 | 1.85 (from 1.865) | 1.697 | 0.008 | 0.025 | hit |
| disk.create | 6.187 | 5.89 (from 5.952) | 6.691 | 0.010 | -0.078 | MISS (rose) |
| disk.unlink | 6.149 | 6.03 (from 6.110) | 6.303 | 0.013 | -0.025 | MISS (rose) |

The geometric mean over 35 rows is 1.296 in both halves. Two rows are more than 3% worse in Breenix time:
- disk.create: +5.6%, ranges overlap, Linux -2.3%;
- memory.driver-mmap: +4.1%, ranges overlap, Linux -17.2%.
Both are reached: the syscall entry's preempt_disable and the final preempt_enable run on each of their syscalls.

Work count, a profiled sample of process.getpid, disk.create (whose bbench case also profiles disk.stat and disk.unlink) and memory.driver-mmap in each frozen tree (`s1fix3-workcount-before-20261203` and `s1fix3-miss-20261203`):
- **getpid**: in-scope IRQ-mask openings fall from 3.00 to 1.00 per call (2,999,316 of 999,772 calls, then 999,983 of 999,983), as section 23.7(1) expected. The calibrated preempt pair falls from 11.9 to 4.39 ns.
- **newfstatat**: openings fall from 53.4 to 7.5 per call (534,982 and 75,368 over 10,011 calls each), against section 23.7(1)'s expected 7.5.
- **openat** (disk.create): openings fall from 1,904,144 to 1,415,357 (-26%). Preempt updates (237,485 and 239,890) and allocations (647,987 and 654,317) per run are unchanged, the mean call stays at 23 µs, and sampled CPU falls from 175 to 152 ms.
- **unlinkat**: the mean falls from 19.9 to 18.0 µs.
- **driver-mmap**: the row times a single mmap of about 7 µs. Its syscall and fault counts are unchanged.

Readings:
- **process.getpid misses.** In the profile kernel the forecast held: the profiled window fell from 0.193 to 0.165 s (-14.6%), and get_pid's kernel time from 0.066 to 0.039 CPU-s. The unprofiled kernel saved about 4.4 ns per call in Breenix time (83.92 to 79.47 ms per million calls) and about 1.4 ns in the paired ratio, against the forecast's 11.6 ns. The forecast's unit cost (section 20's 8.8 ns pair) was calibrated in the `profile` kernel, whose masked update also tallies each opening (`irq_mask_account::opened`, `TALLY_IRQ_MASK`). A production masked update is cheaper than that, so removing it saves less. getpid's time at the head goes to the syscall path itself:
  - `handle_el0_syscall` 24% of kernel samples;
  - the entry and exit path with IRQs masked 20%;
  - `syscall_entry_from_el0` 16%;
  - `rust_syscall_handler_aarch64` 15%;
  - the profile's own `SyscallScope` 16%.
  `breenix_preempt_update` has 1 of 394 kernel samples. User time is 0.072 of 0.172 busy CPU-s.
- **disk.create and disk.unlink rose in ratio, against forecast drops already inside their spreads (section 23.8).** Their work fell. create's +5.6% Breenix move has a before-half spread of 15%, five times the 3% bar, so DEV-187(5) decides it by the work count above. The work count shows fewer masked stretches and no new work.
- **memory.driver-mmap**'s +4.1% has within-half spreads of 27% and 45%, 9 and 15 times the bar, so DEV-187(5) decides it the same way. Its work is unchanged and its path makes no more updates.
- **Disposition.** Both rises are cleared under DEV-187(5) by work count and code reading. The PR is ready, and the merge is left to a coordinator line.

### 23.14 The current-thread read gets the same window (DEV-278, December 5)

- **Deviation from 23.4's scope:** 23.4 made only the count's update and read restartable. The ARM64 current-thread pointer was still read by `percpu_read_u64`: an `mrs` of `TPIDR_EL1` and a separate load, unmasked. A preemptible caller switched out between the two and resumed on another CPU loaded the pointer of the CPU it left. That is a different thread. Reason for the change: in run `hl-seqmem-20261205-h` this ended a BreenFS commit worker's uninterruptible wait with EINTR and no kill pending. The worker's `WakeSignal::wait` reads the pointer in park admission (`context_inputs`, which then refuses the park as `NoThread`) and in `current_wait_must_unwind`. The worker left its loop, and its fsync waiters parked with no one to publish.
- **Change:** `current_thread_ptr` calls `breenix_current_thread_read` (`mrs x9, tpidr_el1`, `cbz x9, 1f`, commit `ldr x0, [x9, #8]`), and `rewind_preempt_window` lists its window with the other three. The window makes no store, so 23.5's argument applies unchanged. x86 reads the pointer with one `gs`-relative load and has no such window.
- **Checks:** `tests/arm64_preempt_update_structure.rs` `the_current_thread_read_is_a_rewound_window`, and `task/preempt_window_oracle.rs` case R2. R2 interrupts the read at each boundary before its commit, migrates it to CPU B through the production IRQ path, and requires T's own pointer.

## 24. Unmasked ARM64 per-CPU slab magazine hits (DEV-228(4), DEV-229(4)–(5), December 3)

DEV-229 adopts restartable push and pop for the loaded magazine on ARM64, with a bounded owner IPI for reclaim. x86-64 keeps its current magazines, masking, reclaim and interrupt entry paths. This note follows the E1 allocator that replaced the heap described in audit §2 R3. It addresses the IRQ exclusion cost identified in §23.9. Source anchors below were read at `origin/main` `d84e19c58`. The performance reference is the measured #3520 after half in ledger line 786.

### 24.1 Where the exclusion lives today

- `KernelSmall::take` and `give` (`kernel/src/memory/kmem.rs:336–351`) mask around `named_cpu()` and the entire `KMEM.alloc/free` call. The mask pins the CPU through slot lookup and prevents a same-CPU IRQ from entering the allocator while the thread has the magazine or a shared slab lock. The slab's private `SpinLock` does not pin the task. The initial take uses try-locks, but a reentrant take could spuriously miss into reclaim/reserve and a reentrant free could wait for its own interrupted owner. Leaving the mask around only the lock would also be wrong. After migration from A to B, a saved CPU number would select A's magazine, while B's interrupt mask excludes only B's handlers. The old lock would still serialize remote access if kept, at the cost of losing locality and the assumed ownership. Removing it while retaining a stale CPU lookup allows B to race A and publish a stale pointer/count.
- `magazine.rs:51–90,255–327,365–469` holds the structure. There is one lifetime-published slot per registered CPU, a lock shared by its size classes, and a loaded and previous pointer per class. A magazine holds capacity, a round count and pointer slots. Rounds in `[0, count)` belong to it. Capacities are 15, 31, 63 or 127. Under the lock, a hit accesses loaded, an empty/full loaded magazine may use previous, and an exchange takes the class depot lock. Its filled and empty stacks and pending surplus take the existing working-set policy. The depot drops its lock before retiring detached magazines. Slab, descriptor, magazine-backing and frame locks are reached on misses or retirement. Early boot, null slots and failed CPU registration use the shared slab path. `Kmem::drain`, `release_cached`, `class_live` and `class_stats` can also take a remote magazine lock.
- ARM64's `without_interrupts` counts one opening at the DAIF bracket, including a bracket entered with IRQs already masked (`arch_impl/aarch64/cpu.rs:113–135`). An opening is an instrumentation count. It need not be an enabled-to-disabled transition or a separate interval of hardware latency.

### 24.2 The two designs from §23.9

| Design | Hit and IRQ behavior | Cost elsewhere |
|---|---|---|
| Restartable loaded-magazine push/pop | One CPU-local commit and no spin lock or IRQ mask on a hit. IRQ and thread use the same magazine. The IRQ entry rewinds the interrupted operation before it runs any allocator-reaching work. | A saved-PC check at ARM64 IRQ entry, bounded owner drains and a replacement for the remote snapshot interlock. |
| Separate thread and interrupt paths | Pin before selecting the thread magazine, then keep its existing lock. With §23.4 the pin is cheaper on ARM64. Route hard IRQ and serving softirq takes **and frees** to the shared slabs or a separate IRQ magazine. A shared path still needs IRQ-safe locking. A single separate IRQ magazine still needs nesting exclusion, so it needs a mask, per-level storage with overflow handling, or a restart protocol of its own. | Shared paths move RX traffic onto globally contended locks/reserve. Separate IRQ banks keep more objects per CPU and need drain and accounting support. The thread pin pair and lock remain per hit. |

Choose restartable hits on ARM64. This keeps the existing ARM64 IRQ consumers on the local fast path. Use the same saved-PC mechanism as §23.4, with magazine-specific windows. Keep swaps, refills, spills and shared backing work in the existing masked slow operation. Splitting the current blanket bracket at the hit boundary is a DEV-39(2) detail relative to §23.9's shorthand because the slow path can mutate several pointers, transfer ownership across CPUs and call backing code. This is a proposal to remove the per-hit opening. Unmasking depot or backing work would need a separate design.

### 24.3 Hit, fallback and remote ownership

1. **Resolve the CPU inside each window.** Use two out-of-line assembly helpers with immutable arguments (class and, for push, the object pointer). The window starts before the per-CPU read, then resolves the registered slot, checks the maintenance freeze and selects loaded. ARM64 uses `TPIDR_EL1` and the published per-CPU mapping, with the existing validation before dereferencing any possibly unset base. Slot pointers are acquired from lifetime-published storage. No caller passes a cached CPU, loaded pointer or count. Use assembly scratch registers distinct from the inputs and preserve the call's return state across a rewind. Represent assembly-mutated pair and magazine fields as interior-mutable storage. Hold no Rust mutable reference into them across an interruptible window. Assert layout, widths and alignment against the Rust structs. Keep the operation inside the compiler's memory and clobber contract.
2. **Commit the count once.** Pop at count `n > 0` loads slot `n-1` into a result register, then stores `n-1`. Give checks the object's class and frame/slab identity outside the window, as the existing `Kmem::free` does, while the caller still owns the object. Push at `n < capacity` writes slot `n`, then stores `n+1`. Only the aligned count store transfers ownership. The speculative push store is to the unpublished suffix, and no path reads a round outside the committed prefix. Push publishes the initialized slot with release ordering, including for an owner later handing the magazine to a depot. Use an acquire count load and release count commit (`LDAR/STLR`). On a hit, return the result after the commit with no more magazine accesses. A miss returns only a sentinel, no CPU-local reference. It is safe to make a slow call even when a newly running CPU would have hit.
3. **Resolve again on the slow path.** A miss enters the existing masked path, reads the CPU and pair again and rechecks the conditions. Handle null, frozen, empty and full separately. A frozen or missing slot uses the shared slab path. The same owner-local mask serializes exchanges, drains and slow operations on the pair. No restart region includes a call, lock, wait, frame operation, profile tally or allocator-visible bookkeeping. While the slow path holds the pair or a shared lock, ordinary IRQ/FIQ reentry remains excluded. Keep the depot's lock ordering, low water marks, size adaptation and deferred retirement. On ARM64, return a populated magazine to the depot under its class lock before installing, refilling or populating another local magazine. The previous slot may retain an empty spare. This is a DEV-39(2) slow-path detail. Main can keep both slots populated (`magazine.rs`’s `free`), so the exchange must publish the old full magazine to the depot before the next push to meet DEV-229(4)’s one-magazine bound even if an owner cannot respond.
4. **Bounded remote reclaim.** On the existing reclaim pass, drain locally as today. Publish drain requests in preallocated owner mailboxes and send a drain IPI to each other registered owner whose magazines hold rounds. Select candidates using acquire reads of attachment bits published under the owner mask before an attached magazine can take rounds. Clear the bit only after detach. An attached empty magazine can yield an extra kick. The requester reads no live remote slots or counts. The mailbox tracks request and acknowledgement generations by class so a delayed IPI or an earlier transfer cannot acknowledge a newer request. Publish request generations before kicking the owner. Coalescing is allowed when an owner takes an acquire snapshot of the generations it will service before it looks at the magazine.
   - **Owner.** The drain SGI runs in hard IRQ after `handle_irq` rewinds the saved PC. Keep IRQs and FIQs masked for this SGI's action, including in split-EOI mode where ordinary SGIs can reopen nesting. Service one requested class and at most one populated magazine per entry. With one depot try-lock, detach only the owner's loaded magazine and link it into that class's depot, updating the depot round count under the lock. Release the lock, then release-store the acknowledgement for the observed generation. An owner that finds the magazine empty can acknowledge that observation. A busy depot leaves that generation unacknowledged. Rearm after deactivation for remaining classes in the batch, visiting each at most once per kick so a busy depot cannot cause an IRQ loop. A later request can kick an incomplete class again. The action uses preallocated state and has no backing allocation, slab retirement or wait.
   - **Requester.** Acquire-poll the requested generations until completion or a single absolute deadline for the whole fan-out. The spin is capped by the ARM64 masked-stretch budget. When already masked, charge it against the time left in that stretch. Allow for one bounded local service step before taking it. There is no fresh budget per owner or class. Enter this wait after leaving local allocator mutation, with no depot or slab lock held. A masked requester polls its mailbox before checking outgoing completion on each iteration and services an incoming request inline with the same one-magazine try-only action. The poll runs outside any restart window or live pair mutation, so it needs no saved-frame rewind. Two masked waiters can therefore release each other's rounds without taking either pending IRQ. A late SGI can still complete its own generation; the completed or timed-out requester continues independently. Keep the existing allowed shrinkers and retry the allocation once. `Atomic` retains its local try-only drain and reserve path.
   - **What can differ from main.** Main can obtain remote rounds even while an unrelated mask on their owner blocks IPI delivery, if its magazine and depot try-locks succeed. For class size `S` bytes, at most `127 × S` bytes of reusable objects per non-acknowledging other CPU can remain stranded at this pass, the capacity of one magazine. The largest class (4,096 B) is bounded by **520,192 B per CPU**, and summing the 25 current classes gives **1,794,256 B per CPU** if that CPU misses the deadline for 25 of 25 classes. Sum the per-class bound only over owners that miss that deadline for that class. The byte count measures reusable objects. Page recovery still depends on slab occupancy and frame contiguity. If the retry still fails at that edge, take the existing ENOMEM/OOM path ([E1-13 and E1-14](e1-kernel-memory.md#e1-11-to-e1-20-the-oom-conversions)). Acknowledgement publishes the transfer for use by this pass. Subsequent activity can consume or refill the rounds, as it can after main's drain.
5. **Freeze only for diagnostics that read remote magazines.** An exact `class_live` stamp needs a joint quiescent interval across the registered owners. Copying per-CPU counts independently would recreate the mixed-time reading fixed in the review recorded in `magazine.rs:747–760`. Use the same owner mailbox and delivery with a separate freeze epoch. For a diagnostic release, freeze the owner under its local mask, then drain before acknowledging release readiness. Each drain action transfers one magazine at most. Diagnostic release also returns empty spares in separate actions. Hold the freeze through shrink and the completion check, and report incomplete for a busy or unavailable owner. Serialize diagnostic freezes with a try-only controller turn. Each owner, under its local mask, acknowledges an epoch after its earlier magazine operations, and enters a frozen state. Hits check that state inside the window, and local refill, free and drain paths recheck it under their mask. Frozen owners continue to execute and use the shared slab path. The controller acquire-observes the registered set’s acknowledgements before taking the depot and slab try-locks for each class. Only then does it read the frozen pairs and apply the existing `retiring`, checked subtraction and slab-page operation checks. No payload pointer escapes the freeze. Releasing the epoch after the last read thaws the owners. An atomic epoch/phase transition must make cancellation race safely with a late acknowledgement, and the owner must acquire-observe thaw before using the pairs again. Take no depot/slab lock across the request or acknowledgement wait. A masked, unschedulable or otherwise busy diagnostic caller must be able to give an incomplete answer within the existing retry budget. `class_stats` and OOM gauges can omit unavailable owners as they already do for a busy lock. They can use an acquired, briefly frozen owner sample and read remote magazines only while the freeze is held. `release_slab_caches` and `stamp_slab_classes` need to coordinate remote work outside their current blanket diagnostic mask. Keep only local, bounded masks around the local mutations and existing locked reads.

### 24.4 The interrupted frame is the transaction boundary

- **ARM64.** An IRQ or FIQ saves the preferred return address in ELR_EL1 and the interrupted PSTATE in SPSR_EL1. Both EL1 vector routes reach `irq_handler` and `handle_irq` (`boot.S:276–294,724–749`, `exception.rs:2710`). Rewind at `handle_irq` entry, before acknowledgement, profile scope, split EOI, callbacks or reschedule. For an EL1 frame with saved PC in `[start, commit]`, replace the saved ELR with start. The commit address is inclusive because an IRQ naming it interrupted before the store. Extend the existing §23.4 lookup from #3520 with the magazine pop and push windows, preserving the preemption-count windows. The IRQ restore and switch both consume the modified frame. SError takes the fatal path. Window addresses and metadata must be resident, and the window must contain no instruction that can fault under its preconditions. Unexpected synchronous faults indicate a broken invariant and must not resume into a half-operation. [Arm Architecture Reference Manual for A-profile, DDI 0487, AArch64 exception entry and return and LDAR/STLR](https://developer.arm.com/documentation/ddi0487/latest/)
- **Nesting and preemption.** An entry that can reach the allocator rewinds its own frame before it can execute a same-class pop or push. If an outer push wrote slot `n` and was interrupted before its count update, an inner pop can consume only a committed slot below `n`. An inner push must overwrite its own chosen slot before publishing it. The outer operation reselects and overwrites its slot when it retries. An inner refill or owner drain can replace or retire the old magazine before the outer retry because the rewound code discards its saved pointer. An outer pop interrupted before commit has only a tentative result and must reload it. On a nested IRQ in ARM64's split-EOI window, repeat the same rule on the outer handler's interrupted frame. The original thread frame was already rewound on the outer entry. Serving softirqs via the IRQ epilogue run after the rewind. A synchronous softirq or voluntary switch has no site inside the call-free window. An interrupt after commit, including at the return instruction, keeps the result and resumes after the store. This also permits a preemption immediately after commit with the owned pointer in saved registers.
- **Migration and cross-CPU ordering.** If T is preempted after reading A's identity and resumes on B, the saved PC already points before that identity read. No post-restart path may use the saved A pointer. A switch before start or after commit is harmless. Slots and pair metadata remain mapped during each attempt. During freeze, remote readers acquire-observe ownership quiescence, and data and magazine lifetimes are stable until thaw. Between owners, the existing locked depot handoff orders the initialized slots and count. A count store by itself would not make an uncoordinated remote drain safe. The mechanism extends the restart rule in Bershad, Redell and Ellis, and the two-magazine hierarchy already used by Breenix comes from Bonwick and Adams. [Fast Mutual Exclusion for Uniprocessors (ASPLOS 1992)](https://www.cs.tufts.edu/~nr/cs257/archive/john-ellis/mutex.pdf), [Magazines and Vmem (USENIX 2001)](https://www.usenix.org/legacy/event/usenix01/full_papers/bonwick/bonwick.pdf)

### 24.5 Caller effects

| Caller or execution path | Effect |
|---|---|
| `GlobalAlloc::{alloc,alloc_zeroed,dealloc,realloc}`, `kmem::try_alloc`, and `Front` in `memory/{heap,kmem,kmem_core}.rs` | One opening goes away per successful loaded hit. Compiled Rust callers include collections, reference-counted objects and transitive destructors. Existing checked frees, typed errors, zero-fill and copying stay outside the commit. In-class realloc already avoids a pop and push. A moved block can hit each layer separately. Keep `Normal`, `NoReclaim` and `Atomic` miss routing. The first try is nonwaiting. Context is lowered at the same miss decision, including §23.4's migration-safe ARM64 count read. |
| ARM64 network RX | The hardware front ends raise `NetRx` (VirtIO MMIO/PCI and e1000). `net_rx_softirq_handler` → `process_rx_budgeted` and loopback → `process_packet`/ `process_packet_frames` reach TCP RX queue/child growth and reply construction, UDP recipient collection/datagram allocation, ICMP replies and ARM64's non-TCP multi-buffer linearization. Temporary packet/recipient buffers, dequeues and last-reference drops exercise give. Deferred TX and loopback output can grow buffers during RX. Both inline `do_softirq` routes and pinned `ksoftirqd` execute with the serving count. Existing fallible drops and reserve use on a miss remain. Bottom-half disable alone is neither serving a softirq nor a new context constraint. Code anchors are `net/{mod,tcp,icmp,packet}.rs`, `socket/udp.rs`, `task/softirqd.rs` and `per_cpu.rs:744–797,1207–1237`. |
| Timer and other softirqs | The Timer softirq's `generate_job_control` calls `reserve_timer_signal` (a `try_reserve(2)` that can move the queue), with existing retry on refusal. Keep timer-signal discard and final-reference frees valid. xHCI's Tasklet `deferred_wake` only wakes its worker. The USB enumeration and descriptor allocation run there in thread context. Testing-only registered handlers follow the same serving rules. See `signal/{timers,types}.rs`, `drivers/xhci/mod.rs` and the registration sites in `task/softirqd.rs`. |
| ARM64 hard IRQs | The audited hard-dispatch front ends for timer/IPI, UART/input, NIC, AHCI/NVMe/virtio block, GPU/sound and xHCI acknowledge, publish preallocated records, raise softirqs or wake workers. Their IRQ-exit softirq dispatch reaches the allocating paths above. Separately, timer/scheduler return housekeeping can free existing heap objects. The scheduler overflow path retains weak timer/account references and can drop their final weak or temporary strong references (`task/scheduler.rs:2340–2383,6667–6703`). Those gives are covered before the dispatch can run. Storage completion and scheduler wake transport retain their existing no-heap requirement. Recoverable synchronous faults run under the existing exception context and use the same heap routing. §24.4 covers fatal exception paths. The new fast path must also be correct when a test-only same-class allocation executes on a hard IRQ frame. Production drain IRQs perform only the maintenance in §24.3(4). |
| Reclaim, boot, page and named caches | `allocate_small`, `relieve` and `reclaim_frames` are the remote-drain clients. `release_freed`, `slab_scan`, `release_slab_caches`, `stamp_slab_classes` and `heap_stats` get the maintenance rules in §24.3. Deferred frees within a shrinker still reach the slab layer. `init_cpu_slots` and `register_cpu` preserve the shared fallback up to publication. Direct named-slab `named_take/named_put`, large span/vmap, emergency reserve, buddy page caches and checkpoint loans have their own routing. Only work that reaches `KernelSmall` gains a magazine hit. Synchronous fault paths keep their current allocation and IRQ-state contract. |

### 24.6 Work count and forecast

Count a saved opening for each loaded-magazine take or give that would have entered the old bracket. A balanced, warm slab allocate/free pair saves **two** openings. A miss can still take a masked exchange, and a checkpoint loan, large allocation or same-class in-place resize can contribute to heap request counters without the corresponding take/give pair. Compare like-for-like receipt phases. Line 786 measures the removal of preemption-count brackets, which are a separate cost. Line 787 counts whole-machine work inside coarse windows, including BreenFS workers, and has allocation/reallocation counts without a matching slab deallocation or hit tally.

| Unit | Source work | Forecast of openings removed |
|---|---|---|
| `getdents64` clean call | §21 and §23.3, 53.9 heap requests and 120.1 openings after S2 | About **108** (53.9 × 2) at full warm-hit coverage, about 90% of that census. Residual about 12 in the S2 profile, before crediting any separate reduction from §23.4. |
| One create iteration | Line 787, 154.7–156.6 allocations and 573–625 openings for one openat(O_CREAT), 128-byte write and close. Line 786's roughly 64–65 allocations per openat are a mixed window, and already represented in a per-file figure. | About **310–313** warm-hit candidates per file, or about **3.1 million** per 10,000 files. The paid miss brackets and cross-window frees reduce the useful count. |
| One write+fsync window, per append/sync pair | Line 787 counts 1,614–1,780 requests per pair across 32 appends, 32 timed syncs and four boundary syscalls. Both profiles retained two flushes and one freeze per pair. The image swap attributes much of the work-count difference to B-tree layout. | **At most 3,228–3,560 opening candidates** per write+fsync window on that per-pair basis (two per request at full hit coverage). The share attributable to timed fsync is unknown. Attribute append, actual slab hits and frees, and the induced worker work before forecasting timed savings. |
| One stat | §23.3's 1.72 requests per clean stat. Line 786's after profile gives 17,706 requests over 10,011 calls (1.77) and 7.5 residual openings. | About **3.5** candidates per stat, conditional on slab hits. The 7.5 includes other brackets. |
| One unlink | The unlink windows (`w31`) of `disk.create/report.json` in `wc2-new-1f4be1f-20261203-c` and `-d`, 106.2–112.6 requests and 363–377 aggregate openings per file | About **212–225** warm-hit candidates per unlink. |
| 1 MiB sequential-write iteration | Line 787, 87.9–89.7 requests, 6,783–6,996 total openings across the sequential-write window | About **176–179** warm-hit candidates per MiB. The terminal fsync is already inside the window's amortized count. |

Use line 786's ARM64 paired medians at `f823e637e` as the reference below. The build will calibrate the net cost per removed opening **before its measured pair**. Follow the batch method that produced line 786's `WORK_CAL_PREEMPT` (`kernel/src/profile/mod.rs`, `calibrate`). Bracket eight batches of 256 balanced take/give pairs with ordered guest counter reads. Report the fastest time per pair and keep the eight batch timings. Run a test-only calibration on the same ARM64 QEMU shape with profiling and opening tallies compiled out. Use the same initially loaded classes, CPU affinity and IRQ state for main and the candidate. Alternate pops and pushes to keep the magazine in the loaded-hit range. Subtract an equivalent harness-only batch and divide the main-to-candidate delta per pair by two to get the net cost per opening. Measure pop and push separately in short batches with setup outside the timer and each batch sized to the available rounds or slots. Measure a separate known miss sample for fallback cost. Record the saved DAIF mask/restore cost and the old per-CPU slab `SpinLock` acquire and drop (compare-exchange, acquisition-counter load/store, release store, and the waiting-counter update on the waiting form) as separate components. Use the measured full-path delta, including the restartable helper's overhead, for the forecast. The component timings explain the delta. A separate attribution capture counts real taken/given hits, fallback masks, extra depot exchanges, drain work and IRQ rewind checks. Subtract their incremental costs where they reach each timed row.

| Timed row | Breenix and ratio at line 786 | Candidates to price after calibration |
|---|---|---|
| `disk.walk` | 2.093 ms, 1.697× | About 22,900 per sample (roughly 212 timed calls × 108). The time split comes from §23.8. |
| `disk.create` | 0.2797 s/10,000, 6.691× | About 3.1 million per sample before misses and cross-window frees. |
| `disk.fsync` | 1.694 ms, 2.964× | At most 3,228–3,560 per combined write+fsync window, timed share unknown. CPU savings affect elapsed time only on the sync's critical path. |
| `disk.stat` | 0.01563 s/10,000, 2.747× | About 35,000 per sample at full hit coverage. The #3520 gain is already in this base. |
| `disk.unlink` | 0.1738 s/10,000, 6.303× | About 2.12–2.25 million per sample before backing and non-slab requests. |
| `disk.sequential-write` | 0.5728 s/1 GiB, 1.670× | About 180,000–183,000 per sample at full hit coverage, including the terminal sync and worker activity already counted in the window. |

For other reached rows, multiply the counted loaded hits by the measured net unit cost, then subtract the row’s extra IRQ, miss and maintenance costs. Sequential read's filesystem/cache staging, mmap and faults that allocate heap metadata, fork/exec and compile through syscall and file activity, SSH transport and TCP buffer work can reach the allocator. No qualifying-hit counts for those rows are available here. Userspace malloc and memcpy do their local work outside the kernel magazine path. Their timed VM backing paths, where present, get measured separately in attribution. Pure in-guest AES/HMAC compute and getpid have no direct magazine work. Timer and device IRQ entry changes can still charge any row, including these controls. The forecast and calibration cover ARM64.

### 24.7 Check-first oracle for the implementation PR

Commit the structure and behavior checks separately before the implementation, with the drain scenarios in the behavior check. Keep the main-red assertions visible and record the cases specific to the replacement path. Run each focused final-head check once. Use the existing §23.7 frame-injection pattern and fixed test fixtures, with verdicts emitted after return to thread context.

1. **Structure/work check.** Read the ARM64 production entry points and inspect the linked objects. The hit requirement is red on main because loaded hits enter `arch_without_interrupts` and take the per-CPU lock. Require separate unmasked hit and masked miss branches, CPU selection inside each window, no calls or instrumentation inside, the pop's single count store, the push's single unpublished-slot store and count commit, and no CPU-local access after commit. The first-statement rewind is already present on main for #3520. Require named magazine pop and push start/commit ranges in that lookup, both EL1 IRQ/FIQ routes reaching it before dispatch or migration, and an edit to the actual saved ELR on EL1 frames only. An address at the count store restarts, and its successor keeps the result. Verify that the drain SGI stays masked in split-EOI mode. The later work-count capture must preserve allocation and I/O results.
2. **Kernel interleaving test through the production IRQ path.** Seed small, distinct rounds for the same class on A and B via the actual magazine path, with test-only setup in a private fixture cache using the same magazine helpers and IRQ service logic. Production kernel allocations and unrelated IRQ/softirq work cannot select this cache. The test hook routes only its seeded fixture to the designated IRQ action. At a fixed precommit cut point of a real hit, capture the effective IRQ mask and the saved-register prefix. Raise a designated SGI and use §23.7's trampoline to enter the real EL1 vector with the precise frame when that boundary is interruptible. Use the production handler, IRQ accounting, acknowledgement, nested/return logic and scheduler paths. The trampoline models delivery at the selected boundary. A pending SGI and recorded handler/return witnesses verify the production path was reached. A one-shot testing-only SGI action runs the loaded take on the fixture's class, known to be a hit, and records the result and observed CPU in preallocated storage. The test hook and its action are absent from production images.
   - **Red on main:** for an IRQ-enabled caller, stop at the old hit's equivalent cut point inside the real wrapper and observe that DAIF masks delivery. Keep the SGI pending and let the real masked hit finish. Verify the IRQ is serviced after the bracket via the real vector. The assertion requires the handler to pop A's top round before the outer hit commits, with only one owner of each returned pointer. Main dispatches the handler too late and fails the ownership-order assertion. This tests the latency contract that changes. The old operation is correctly serialized by the mask. The check commit may expose the existing hit boundary under testing cfg, preserving the real mask, lock and ownership order. Use frame injection only at an interruptible boundary in the real operation.
   - **Replacement cases on the restartable path.** The bracket on main serializes the operation or prevents delivery at the injected boundary. These cases exercise the new path; the latency-order assertion above carries the main-red requirement. Interrupt pop immediately before commit and require the nested pop to get the old top and the restarted pop to get the next round. Interrupt push after the slot write and require the nested pop to see only the committed prefix, then check the pushed object appears once. Set up one nested split-EOI case on a rig with that mode enabled. Take the outer IRQ through an edge SGI, deliver the inner SGI at the outer IRQ-side hit, and verify the two IRQ frames and hardirq depth. Interrupt after commit and assert the frame resumes past it with exactly one ownership transfer. For migration, send `SGI_RESCHEDULE` at the precommit boundary, arrange an eligible dispatch of T on B with the existing §23.7 affinity handshake, and require T's return to use B's top with A's rounds conserved. Repeat with preemption braked to require same-CPU restart. At the same precommit cut point, cover an owner drain before the suspended thread runs again. Check late freeze acknowledgement and cancellation at fixed owner/controller boundaries in the same kernel fixture. Require coherent scratch/committed ownership, late cancellation handled, and a successful release only after owner acknowledgement. Assert exact pointers, counts, CPU, nesting level and saved-PC side of commit. A test that fails to reach its specified frame or schedule must fail visibly.
3. **Drain protocol oracle.** Drive fixed mailbox, depot-lock and counter steps through the same fixture. Use a fake clock for the wait deadline, with explicit poll and retry witnesses.
   - **Bound and failure.** Fill through a slow-path spill with an empty spare present. Assert only one magazine's rounds remain local and that the spilled rounds are already in the depot. Withhold a remote owner's IRQ past the deadline while its locks are free, and let a second owner acknowledge. At the fixed boundary before retry, have a competitor consume the available rounds for the requested class, including any just transferred, so the withheld rounds are the only remaining supply. Require exactly one retry and the existing allocation failure with only the non-acknowledging owner's rounds still local. Count stranded bytes against `127 × class size` per owner per class, including a full maximum-capacity magazine. Main would drain the masked owner inline in this fixture and succeed. Release the delayed IRQ and verify that it transfers the rounds exactly once. Publish a newer request after the handler snapshots the pending generation and require the earlier acknowledgement to leave it pending.
   - **Mutual drain.** Start the fixture at the remote phase. Give A and B one populated magazine each in distinct classes, as if each CPU had refilled after its initial local drain. A requests the class held by B, and B requests A's class. With IRQ delivery masked on both, publish both requests before either starts polling and deliver neither SGI during the wait. Each owner must service its inbound request in its wait loop, observe the peer's release acknowledgement before the shared test deadline and complete the single retry. Assert neither waits with a depot lock, each side transfers once and the late SGIs leave counts unchanged. With polling removed, both waiters hit the deadline. Main's inline drain has no request/acknowledgement wait to exercise.
4. **Execution boundary.** For the later implementation, use the focused ARM64 QEMU oracle and the calibration and count captures needed for the pair. Run oracle boots, acceptance boots and the all-rows pair under `breenix-bench-sitting` per DEV-228(2). Honor DEV-100's 02:00–02:20 ET quiet window and restic gate. Keep both target builds warning-clean. DEV-30 reserves effort suites for the end of the program. This design PR runs documentation checks only.

### 24.8 Risks and decision

1. A return path that skips rewind can duplicate a pop or publish a stale CPU address. Keep vector and frame coverage in the structure check. A duplicate commit, an out-of-range scratch access or an uncovered ELR route blocks the implementation.
2. Repeated IRQs can restart a hit repeatedly. Count restarts in attribution builds and measure loaded-hit latency and IRQ cost with attribution disabled. Keep the allocator fallback safe from reentry on an interrupted owner.
3. Masked delivery and busy depots can postpone reclaim. Report request, completed transfer and timeout separately. For the diagnostic release in `test_control.rs`, which disables preemption through the GPU table-spare copy, service the caller's own request inline under its local mask. Preserve incomplete/EAGAIN when remote progress misses the diagnostic deadline. The release/stamp completion contract and frame accounting must survive frozen fallback allocations and owner unavailability.
4. Any trap that can resume or call the allocator inside a window needs the rewind or must be excluded by the instruction and mapping invariants. Audit ARM64 kernel debug paths. Keep per-CPU data and magazine pages resident until ownership transfer, including during CPU setup and future teardown.
5. Price the warm-hit savings with the no-profile calibration before the pair. Measure the additional depot exchanges from keeping the spare empty, the IRQ rewind cost and drain overhead. Schedule after §23's preemption work and the open-path mount-table fix in DEV-228(4).

DEV-229(4)–(5) resolves the review hold. The ARM64 build follows §24.2–24.4 and the check-first cases in §24.7. Record fit-to-code details in this section under DEV-39(2). Changes to data structures, subsystem interfaces, lock order or phase boundaries go back to the coordinator.

### 24.9 Build forecast, written before code (lane P, December 3)

DEV-230(3) starts the build. This forecast is written before any kernel change, from §24.6's counts and line 786's after-half medians at `f823e637e`. The pair's before half (origin/main) re-measures each base. The unit cost is the net saving per removed opening: the DAIF save, mask and restore, plus the per-CPU slab `SpinLock` acquire and drop that each hit also loses, minus the restartable helper's own cost. It is provisional here. DEV-229(5) sets a central 1.5 ns. The range, 0.5 to 3.0 ns, runs from a helper that costs nearly what it removes, to line 786's production masked update of about 4.4 ns less a call. The no-profile calibration of §24.6 replaces it before the pair. Section 24.10 records that calibration.

| Row | Base (line 786) | Openings removed per sample, at full warm-hit coverage | Saving at 1.5 ns (range) | Forecast ratio (range) |
|---|---:|---|---:|---:|
| `disk.walk` | 2.093 ms, 1.697× | about 22,900: getdents64 about 108 of its 120 openings after S2 (53.9 requests, each a take and a give), over about 212 timed calls | 34 µs, 1.6% (0.5-3.3%) | **1.669** (1.688-1.641) |
| `disk.create` | 0.2797 s, 6.691× | about 3.1 million per 10,000 files (310-313 per file), before misses and cross-window frees | 4.65 ms, 1.7% (0.6-3.3%) | **6.580** (6.654-6.468) |
| `disk.fsync` | 1.694 ms, 2.964× | at most 3,228-3,560 per write+fsync window; the share on the timed sync's critical path is unknown | at most 5.3 µs per window, at most 0.3% if the whole saving were timed | at most 2.955; no drop is predicted, because the timed share is unknown |
| `disk.stat` | 0.01563 s, 2.747× | about 35,000 per 10,000 stats (about 3.5 per stat, 1.72 requests) | 52 µs, 0.34% (0.1-0.7%) | **2.738** (2.744-2.729) |
| `disk.unlink` | 0.1738 s, 6.303× | about 2.12-2.25 million per 10,000 files | 3.3 ms, 1.9% (0.6-3.8%) | **6.184** (6.263-6.065) |
| `disk.sequential-write` | 0.5728 s, 1.670× | about 180,000-183,000 per GiB | 0.27 ms, 0.05% | 1.669 (flat) |

- **Each forecast drop is smaller than its row's spread.** Line 786's halves show spreads of 15% (create), 7% (unlink), 24-29% (walk) and about 70% within one half (stat, DEV-187(1)). So the pair is not expected to resolve any of these rows. A row that falls by less than half its predicted log drop is reported as a miss and profiled (DEV-123(4)). The attribution capture's counts of hits taken and given, fallback masks, depot exchanges and drain work settle what the change did on each path.
- **Costs the change adds.** Keeping the spare empty on ARM64 (§24.3(3)) turns some of main's local loaded/previous swaps into depot exchanges under the class lock. `handle_irq` compares each EL1 frame against four windows instead of two. A reclaim that finds other CPUs' magazines populated now sends drain IPIs and waits up to the bound in §24.3(4). The calibration and the attribution capture price the first two. The third runs only when an allocation has failed once.
  - DEV-254(2) measured the first on process.fork-exec: 5.0 masked depot exchanges each way per fork-exec at afb06cc26 against 1.4 on main d92e4c2de, spread over the small classes. Installing the depot's whole magazine left an owner that alternates allocations and frees across the boundary at the full edge, so it spilled again on its next frees. A refill whose class last spilled on that owner now moves half of the depot's magazine into its emptied loaded magazine, which stays loaded, and returns the depot's magazine with the other half, in the same exchange under the class lock (`owner_refill`, `OwnerState::spilled`). The one-magazine bound of §24.3(4) is unchanged. A refill with no spill before it installs the magazine whole, so a one-way flow still trades once a magazine. Host checks: `an_owner_alternating_across_a_magazine_boundary_settles_without_depot_exchanges` (red at afb06cc26), `a_refill_with_no_spill_before_it_installs_the_depot_magazine_whole` and `the_split_refill_keeps_the_loaded_magazine_in_place` (red at ecf8a7786, whose first form published the emptied loaded magazine and installed the depot's; that kernel failed 2 of 2 profile boots with a stack overflow in breenfs-commit, root cause not found in the host model).
- **Other rows.** A row whose syscalls allocate kernel heap objects of a page or less reaches the change. A row this table does not name gets the DEV-82(2) reading (DEV-114(1) if the code shows it does not reach the slab layer). The x86-metal rows do not change: x86-64 keeps its magazines, masking and reclaim (DEV-229(5)).

### 24.10 Calibration, revised forecast and fit-to-code details (lane P, December 3)

**Calibration.** `kernel/src/memory/slab_calibrate.rs` (feature `slab_calibrate`) runs once on the boot CPU, in an ARM64 kernel built without `testing`, `boot_tests` or `profile`, so no IRQ-mask opening keeps a tally (line 786's lesson). Each figure is the fastest of eight rounds of 256 calls, on QEMU with HVF, 4 vCPUs. One boot at main's code (`5da6706f5`, before the change) and one at the change (`ad7c50a57`) gave these figures, in picoseconds per call:

| Figure | Main | Change |
|---|---:|---:|
| Empty call (the loop's own cost) | 813 | 813 |
| One `arch_without_interrupts` opening around an empty closure | 4,069 | 4,069 |
| One uncontended acquire and release of the slab `SpinLock` | 5,696 | 5,696 |
| One `KernelSmall::take` and `give` of 64 bytes, both hits | 13,346 | 5,859 |

The hit pair falls 7,487 ps, which is **3.74 ns per removed opening** (a pair is two openings). The components explain it: each opening loses a mask stretch (4,069 - 813 = 3.26 ns) and a lock pass (5,696 - 813 = 4.88 ns), 8.14 ns together, and the restartable call, its CPU resolution and the `check` before a give cost back about 4.4 ns. The measured 3.74 ns replaces §24.9's provisional 1.5 ns. It lies above that section's 0.5-3.0 ns range because the range left out the lock pass.

**Revised forecast.** The opening counts are §24.9's; only the unit changes. The pair's before half re-measures each base, so the predicted after ratio is the before ratio less the fraction below.

| Row | Openings removed per sample | Saving at 3.74 ns | Fraction of line 786's time | Forecast ratio from line 786 |
|---|---|---:|---:|---:|
| `disk.walk` | about 22,900 | 85.6 µs | 4.1% | **1.628** |
| `disk.create` | about 3.10-3.13 million | 11.6-11.7 ms | 4.1-4.2% | **6.413** |
| `disk.fsync` | at most 3,228-3,560 per window, timed share unknown | at most 13.3 µs per window | at most 0.8% | at most 2.941; no drop predicted |
| `disk.stat` | about 35,000 | 131 µs | 0.84% | **2.724** |
| `disk.unlink` | about 2.12-2.25 million | 7.9-8.4 ms | 4.6-4.8% | **6.007** |
| `disk.sequential-write` | about 180,000-183,000 | 0.68 ms | 0.12% | 1.668 (flat) |

The spreads in §24.9's first bullet still exceed most of these drops. Each named row is a MISS if its log drop is less than half the predicted one, and a MISS is profiled. Keeping the spare empty adds depot exchanges, and the drain adds IPIs only on a failing allocation; the calibration does not price either.

**The masked-stretch bound (DEV-230(2)).** A requester waits at most `DRAIN_WAIT_NS` = 200 µs, a production constant (`memory/magazine.rs`, `owner`), for the acknowledgements of one fan-out, holding no lock; masked or not, it is the same single deadline, and a masked requester also serves its own mailbox inline. No production masked-stretch budget exists to charge the wait against, so the plan's "time left in that stretch" (§24.3(4)) is this constant. The owner's drain action is one class per interrupt: under the depot lock, with interrupts masked, it links the loaded magazine (and the empty spare) into that class's depot, constant work with no copying of rounds. The bytes that can stay with an owner that does not acknowledge in time are those of §24.3(4): at most one magazine per class, `127 × S` for a class of `S` bytes and 1,794,256 B per CPU over the 25 classes.

**Fit-to-code details (DEV-39(2)), one sentence of reason each.**

1. *Mailbox.* Each owner has one request generation and a class mask, not a generation per class; an owner acknowledges the generation it saw once each requested class is moved or found empty, which keeps the mailbox a fixed size with no allocation and still leaves a newer request pending after an earlier acknowledgement.
2. *Window root.* The two windows read their layout (the per-CPU array, the slot table, the pair and frozen-word offsets) from an immutable root (`FastRoot`), so the kernel cache and the oracle's fixture run the same instructions.
3. *CPU resolution.* The window resolves its CPU from `TPIDR_EL1` by a range check, a 64-byte alignment test and a `cpu_id × stride` comparison, which avoids a division and validates the base before any per-CPU load.
4. *`class_stats` on ARM64* reads this CPU's magazines only, as main's reader already omitted a CPU whose lock was busy; remote owners are read only under a freeze.
5. *A frozen owner* serves the freeze first and leaves drain requests pending until it thaws, so a freeze reading sees magazines that did not move under it.
6. *Freeze turns* use the same `DRAIN_WAIT_NS` deadline, and the kernel callers (`stamp_slab_classes`, `release_slab_caches`) retry a turn up to 50 times before reporting it incomplete.
7. *The drain protocol oracle (§24.7(3))* runs in `tools/kmem-host-tests/tests/slab_owner_drain.rs` on the production `Kmem` code with a fake clock, rather than in the kernel fixture, because its fixed mailbox, deadline and retry steps need a deterministic clock and delivery order that a kernel boot cannot hold.
8. *The freeze's late-acknowledgement and cancellation cases* are in the same host test, for the same reason.
9. *The host bound case* runs through the allocator's front since the review of #3537 (detail 19); the newer-request case is its own test, with one owner.
10. *Same-CPU restart* is checked with a runnable W on A (the Preempt partner), which stands in for "preemption braked": T is switched out at the boundary and resumes on A.
11. *The nested split-EOI case* is not built in this PR, because it needs a rig with that mode set for the test; the structure test checks that the drain SGI's handler stays masked in that mode, and the boundary cases cover one IRQ frame each.
12. *The test SGI* is SGI 15, enabled only in `boot_tests` kernels, so production images have no test action.
13. *Restarts are not counted.* The rewind runs as `handle_irq`'s first statement, where a counter would add work to each IRQ; the profile kernel counts hits, slow paths, drain kicks, serves and timeouts instead.
14. *The oracle's partner W* reads T's saved ELR and acts with preemption disabled; without that, T could run between the read and the action and invert the order the case checks (7 of 7 FAILs in one instrumented boot at `ad7c50a57` had this shape; fixed in `76cfd606e`).
15. *An idle-loop defect on main surfaced in the oracle boots.* `Dispatch::has_ready_work` held a run-queue try-lock with interrupts enabled after WFI, and an interrupt then panicked in `rq::local` ("took its run-queue lock while holding a scheduler lock"); it now masks (`35fe386a4`, check `9c9f2a17b` red before it).
16. *Inline service masks IRQs and FIQs* (review of #3537, Critical): a wait poll serves its own mailbox only inside `RemoteEnv::quiet`, which the kernel runs under `arch_without_interrupts`, and treats DAIF.I or DAIF.F as "may not take the kick", because VMware delivers the GIC's interrupts as FIQs and the inline action edits the owner's pair, which §24.3(4) keeps IRQ- and FIQ-masked.
17. *One service step per poll* (review of #3537): a masked poll serves one step of its own mailbox and then reads the clock, which is how this build reads §24.3(4)'s "one bounded local service step", so requests that keep arriving cannot hold a waiter past its deadline.
18. *The requester's own CPU is asked too*, where §24.3(4) says "each other registered owner" (review of #3537): the requester names its CPU with interrupts enabled and can migrate between its local drain and the fan-out, so leaving out the CPU it named could leave the one it migrated to unasked; that CPU serves its own request through its drain SGI or its masked polls, and the local drain before it has usually emptied its magazines of the classes.
19. *The drain oracles reach the production path* (review of #3537): the requester's loop and the drain SGI's body are `Kmem::drain_others` and `Kmem::drain_interrupt`, which the host tests drive through `Front::allocate` with 127-round magazines (set by a `cfg(test)` depot-size setter, since growth needs contended intervals); the kernel oracle's Drain partner is a requester on CPU B whose `SGI_SLAB_DRAIN` T injects, and `kmem::drain_interrupt` also serves the fixture's mailbox in `boot_tests` kernels.
20. *The partial-mask predicate is a pure function* (fix-only review of #3537): `owner::daif_holds_drain_off(daif)` in `memory/magazine.rs` decides for `KernelEnv::masked`, so a host test can give it DAIF.I alone, DAIF.F alone, both and neither, which a kernel read of the live register cannot.
21. *The kernel's own drain call is checked by structure* (fix-only review of #3537): the fixture's acknowledgement comes after `KMEM.drain_interrupt` in the same handler and does not depend on it, so `tests/arm64_slab_magazine_structure.rs` requires that call to be unconditional in `kmem::drain_interrupt` rather than routing the fixture through it.
22. *The oracle's Drain partner counts the injected entry only* (fix-only review of #3537): T reads CPU A's IRQ entry count (`IRQ_TOTAL`'s row, counted by `handle_irq` before it acknowledges) with A masked before it injects, and the fixture's drain hook records the count when it acknowledges. A drain from a later entry, where a pending timer took the injected one, defers the boundary like a switch that did not happen (retried up to `ATTEMPTS`, then a visible failure); the decision is `task/slab_drain_entry.rs`, which a host test checks, since §24.7(2) asks for the drain at the boundary and a later one sets an order the case does not choose.
23. *Exactly one retry is counted* (fix-only review of #3537): the host front records each slab attempt's `wait`, and the bound case requires the first attempt and one retry on both branches, as §24.7(3)'s "exactly one retry" reads.
24. *The masked poll's clock order is witnessed* (fix-only review of #3537): the host `Env` advances its clock inside `quiet`, so a poll starting 1 ns before its deadline with a 2 ns service step must time out after that one step, for the requester's wait and for the freeze controller's.
25. *The kernel-stack ownership oracle judges frames by its own slots* (DEV-248(3)): `allocate_kernel_stack` counts a stack's frames before its 128 KiB zeroing and its slot after, so another thread's allocation straddling the oracle's first or last read split the global frame and slot deltas by one stack, and this PR raises the other-thread allocations in that window. The split is a read race, not an accounting defect: each counter is right at its own point, and only boot tests read them. Boot-test kernels now record each slot's mapped frames, which an enrolment takes once, and a cohort return adds its released frames; the oracle checks those against `KERNEL_STACK_PAGES` per enrolled and returned slot. Its stress window opens from a boot-test probe inside one allocation's counter window, so each boot runs the straddle. A boot of this oracle alone failed at a76d88632 on the global deltas (`frames_mapped_delta=32000` against 1,001 slots), and the check passed at 19ecf67d9.
26. *The same oracle's orphan bound uses the frame tally* (DEV-242(3a), DEV-248(3)): the oracle required the global frames-in-use count to rise by less than 128 frames, which slab growth moves since #3302 (516 in that lone-oracle boot at 19ecf67d9, -95 to 121 in the slab head's 20-boot service-sequence gate). The stress window now opens #3536's `OracleWindow`: `frame_used_bounded` is 1 when it kept no frame it claimed, the tally must see at least `KERNEL_STACK_PAGES` frames per enrolled slot, and `frame_used_delta` stays in the line as the global count, printed only. The field keeps its name so the gate patterns are unchanged (DEV-39(2)).
27. *The slab window oracle counts T's saved ELR only before T's injected window returns* (DEV-248(3), DEV-39(2)): `kthread_entry` frees T's closure box through `breenix_slab_push` once the closure returns, and a switch there leaves T's saved ELR at the window's start after T's own push committed. The oracle took that ELR for T suspended in its injected window and failed push/preempt in 2 of 20 service-sequence boots at 5b9faeda3. T now records that its injected window returned, the reader records the flag with the ELR, and a read after the return is a deferral. A reentry check commits T's push and injects into a later push window: it failed at 9fb845cf4 (the boundary sweep failed the same way at k=7 in that boot) and passed at 0c9332d35. An attempt whose read falls outside the later window (the reschedule did not switch T there, so W's pop can follow both pushes) is injected again without the order checks, after 1 of 20 gate boots at 7cf834d41 failed on that path. A preemption case whose W stopped waiting before T injected (its 4 s wait passed while other boot tests held CPU A, 1 of 20 gate boots at 608f27f32) is a deferral too: the injection found no W, so the case did not reach its boundary. A give-up check with W's wait at 0 failed at 0544a9966 and passed at dae9da41e.
28. *The three ARM64 BreenFS stack budgets walk the call graph* (DEV-39(2), merging #3542 at 5d64203e6): main's boot and single-root budgets listed their frames, and at 5d64203e6 LLVM inlines `recover_detailed`, `recovery_service::evaluate` and `FrozenCommit::prepare` in the production and profile kernels, so the lists raise "expected one symbol" before measuring; the boot budgets now walk from `kernel_main_linked` to `recover_capped` (or `recover_detailed`) and to `FrozenCommit::prepare` (or `recovery_service::prepare`, where it is inlined), with main's 272-byte and 16 KiB reserves unchanged, because only the call graph finds the frames a list names by symbol.
29. *A Migrate read places T only while V holds CPU B* (DEV-276(3), DEV-39(2)): detail 27's rule judged a read after T's return as "T first on A", which holds for Preempt (T stays pinned to A) but not for Migrate, where V's hold on B ends after `WAIT_NS` and T can then run its window on B before U reads. #3579's merge gate at 2150ade0e failed pop/migrate k=0 that way on cortex-a72 (serial line 923: `cpu=2`, `t_got=b2`, `b_loaded=2`, `returned_at_read=1`; B's top went to T, so the slab's order held, and the oracle expected a2). V now sets `V_RELEASED` when its hold runs out of time, before it lets B schedule again (a hold that ends because T recorded its result leaves it clear: T's window then ran on A), U records it after its ELR read, and the order is `task/slab_window_witness.rs`, which a host test checks: a read that ends after V's hold ran out is `Unplaced`, a deferral injected again without the order checks, like detail 27's give-up path. The rule moves into a pure module rather than lengthening V's hold, because any bounded hold leaves the same race and the hold keeps B's preemption off for its length. A read in the window before T returned while V holds B is still the only exercised switch. The host check failed at 7e844be90 (2 of 5: each read after V let B go gave `TFirstOnA`). The first fix, 9cbeeb31b, set the flag however the hold ended; its cortex-a72 gate boot recorded 10 `b_free=1` attempts, all given-up reschedules with T's window on A (`cpu=1`), which lost their order checks, so the flag now records only a hold that timed out. The review of #3580 found the same gap on U's own give-up: U stops waiting when its deadline passes before T injects, sets `U_READ`, which ends V's hold without setting `V_RELEASED`, and does not read T's ELR, so a T that injects afterwards can migrate to B and take b2 while the oracle expects a2. U now records `U_GAVE_UP` (logged as `u_gave_up`), and the witness's `Read.gave_up` makes such a read `Unplaced` too. The flag goes into the witness rather than being folded into `b_free` so that the host test reaches the rule, and the host check failed at dbf60c984 (1 of 6: the give-up read gave `TFirstOnA`).

## 25. S1 fix 4: one mount-table read per pathname walk (lane P, December 3)

DEV-228(4). Written before the code. The base is the hl-main4 headline (ledger line 779, origin/main 1f4be1f7f, ten pooled samples per row):

| Row | Breenix | Linux | Ratio |
|---|---:|---:|---:|
| disk.create | 0.2695 s (26.95 µs per file) | 0.0419 s | 6.427 |
| disk.unlink | 0.1784 s (17.84 µs per file) | 0.0278 s | 6.412 |
| disk.walk | 2.235 ms | 1.246 ms | 1.793 |
| disk.stat | 17.07 ms | 5.59 ms | 3.053 |
| compile.bmake | 4.832 s | 3.292 s | 1.468 |
| compile.bcc | 14.19 s | 7.02 s | 2.022 |

### 25.1 What a walk asks the mount table today

`namei::walk_with_unlink` is the full walk. openat (plain, O_CREAT, O_CREAT|O_EXCL and O_DIRECTORY), unlinkat, mkdirat, renameat, linkat, symlinkat, faccessat, execve's lookup and chdir resolve through it. So does newfstatat when the cache-only stat has no answer. On each component it takes the global `MOUNT_TABLE` lock and scans the table for:

- the namespace root, twice, whenever the directory stack is empty (`namespace_walk::top` calls `Mount::root()`, which is `find_mount("/")`, and then `root_inode`): the first component of an absolute pathname;
- the virtual cover of the name in the current filesystem directory (`mount::virtual_cover`);
- the current mount's filesystem (`mount::filesystem` in `walk_node`), when the top frame holds no pin: the first component, and the first after each crossing;
- the cover of each directory it finds (`mount::enter`).

For an n-component absolute pathname in the root mount that names a file or an absent name, that is 5 for the first component, 2 for each later directory and 1 for the final name: 2n + 2. A directory as the final name adds its `enter`: 2n + 3. `sys_open_from` then asks `mount::flags_at` once.

- The rig's bbench files sit at `/etc/breenix/test-ssh/home/bbench/data/<run>/<sample>/<shard>/artifact-<n>.o`, 10 components (sshtest's home is `/etc/breenix/test-ssh/home`, `scripts/create_ext2_disk.sh`). A create's openat is 22 + 1 = 23 acquisitions. Ledger line 787 counted 23.0 mount-table locks per file in disk.create's timed window, which holds the openat, write and close.
- disk.walk's setup creates files 13 components deep (`target/release/<area>/pkg-<n>/`), 2 × 13 + 2 + 1 = 29 per openat. Section 20 counted 28.79 per clean openat in that window.
- A relative pathname from a working directory other than `/` first rebuilds the directory's frames (`namespace_walk::ancestry`). That costs the mount's root inode, one bind-cover question per ancestor, and the namespace root. The compile rows' relative opens pay this. The bmake profile at section 22's head counted 5,935 acquisitions over 343 clean openat calls, 17.3 per call.

### 25.2 The change

- **One view per walk.** `mount::namespace_view()` takes the table once. Under that acquisition it copies:
  - the namespace root's id and root inode, as `Mount::root()` and `root_inode` give them (`usize::MAX` and 0 when no entry is `/`);
  - the root mount's filesystem as `mount::filesystem` returns it: an `Arc`, or its ENOENT or EOPNOTSUPP;
  - the path cache's topology generation;
  - each crossing in the table, in table order: each cover key with what `enter` returns for it, and each virtual cover's parent key and final name.
  The copy is in fixed stack arrays (16 covers, 8 virtual covers, 16-byte names), so the walk makes no new heap allocation. A table that does not fit leaves the view incomplete, and the questions it cannot answer go to the live table.
- **The walk asks the view** for the namespace root, the virtual covers, the covers and the root mount's filesystem. Main's other reads stay live: a non-root mount's filesystem after a crossing, `covered_parent` for `..` out of a daemon mount, the working directory's ancestry, and any question an incomplete view cannot answer.
- **Closing check.** A walk starts again on a new view when the topology has moved since the view was taken (section 25.7 replaced the first version, which checked only walks that had read the live table). The walk reads the topology with `path_cache::topology()`, a lock-free load. It checks before the unlink callback can edit, and before it returns any other result, error results included. After 16 restarts the walk fails with EAGAIN, as `sys_open_from` does when its own 16 attempts run out. (Section 25.8 replaces this outcome: the walk finishes on the live table.)
- **The cache-only stat** (`cached_stat_from`) uses the same view in place of section 22's `RootView`. It asks the same questions about the root mount.

### 25.3 Contracts

- **A racing mount or unmount gives the old answer or the new one, not a mix.** The five table edits that add, remove or rebind an entry (`register`, `register_with`, `mount`, `bind_home_if_unmounted`, `unmount`) advance the topology while they hold the table (section 22).
  - A walk answers only when the topology at its closing load equals the view's. No edit landed between the copy and that load, so the copied table and the walk's live reads describe the table as it still is when the walk returns.
  - An edit after the copy advanced the topology before releasing the table, so the closing load sees it, and the walk starts again on the new table and gives the new answer.
  - Main checks each question against the table as it is at that moment, so it can mix. `a_walk_answers_from_one_table_across_a_racing_mount` shows main returning ENOENT for an unmount that lands between its crossing into a mount and its request for that mount's filesystem.
- **No freed mount.** The view holds the root filesystem by `Arc` and otherwise copies mount ids and inode numbers. Mount ids are not reused: `MountTable::allocate_id` counts up, and `insert` raises `next_id` past any id it inserts.
- **Crossing a mount point switches filesystems as main does.** For a key, the view's cover answer is the first copied entry with that cover, in table order. That is what `MountTable::enter` finds and `mount::entered` returns. The virtual-cover answer is the first virtual entry with that parent key and final name, as in `mount::virtual_cover`. The walk asks in the same places and order, so it crosses at the same components.
- **Results and errors are byte-identical.** On an unchanged table each question returns what main's live read returns. The targets, the physical pathnames, the errors (ENOENT or EOPNOTSUPP for a missing or non-filesystem root) and the path-cache calls, in their order and with their counters, are as on main. A restart happens only after a topology change.
- **Side effects.** The one side effect inside a walk is the unlink callback. The walk checks the view before calling it and does not start again after it has returned an answer. A callback that declines has not edited: `unlink_file` declines for directories that may cover mounts and for backends that need the regular lookup (`vfs/mod.rs:452-457`).

### 25.4 Work-count oracle (check first, 6e05ff466)

`tools/vfs-host-tests/tests/name_cache.rs`:

- `open_walks_read_the_mount_table_once`: the rig's path shape (10 components in the root mount, `/dev` and `/proc` virtual mounts, a cover elsewhere). On main the table is taken 22 times for a plain open, 22 for an O_CREAT open of an absent name, 22 for O_CREAT|O_EXCL, 21 for an O_DIRECTORY open of the 9-component parent and 22 for an unlink. The check asks for 1 each.
- `a_walk_answers_from_one_table_across_a_racing_mount`: an unmount, and then a mount, of `/m` published just before each of the walk's acquisitions in turn (a `cfg(test)` hook in `mount.rs`). Only the answer of the table before or after the change is accepted. Main fails at acquisition 6 with ENOENT.
- `open_walks_cross_nested_mounts_as_before`: a cover inside a non-root mount, `..` back out of it, an absent name in the inner mount and a virtual mount under a non-root mount. A guard; it passes on main.

### 25.5 Forecast

Section 20's guest-timed unit costs: the namespace root 14.0 ns, a virtual-cover probe 7.7 ns, a cover probe 7.2 ns. A filesystem lookup is a scan and an `Arc` clone, taken here as 7.7 ns. For the rig's 10-component create walk that is 14.0 + 7.7 + 7.7 + 7.2 + 8 × 14.9 + 7.7 = 163.5 ns. The view adds one scan and its copy. Section 22 put the root-only copy at about 0.03 µs; this copy holds the crossings of each mount, so take 0.04 µs. The net saving is about 0.12 µs per create or unlink walk, and about 0.14 µs per directory open of 10 to 12 components.

| Row | Base ratio | Breenix per op | Saving per op | Predicted ratio |
|---|---:|---:|---:|---:|
| disk.create | 6.427 | 26.95 µs per file | 0.12 µs (0.45%) | 6.40 |
| disk.unlink | 6.412 | 17.84 µs per file | 0.12 µs (0.67%) | 6.37 |
| disk.walk | 1.793 | 2.235 ms per walk | about 111 directory opens × 0.14 µs = 16 µs (0.7%) | 1.78 |
| disk.stat | 3.053 | 1.71 µs per stat | about 0: a larger copy (about 0.01 µs) against the 4% of stats that miss and take the full walk | 3.05 |
| compile.bmake | 1.468 | 4.83 s | 384 openat × about 0.15 µs ≈ 0.06 ms (0.001%) | 1.468 |
| compile.bcc, bld, bobj | 2.022, 1.490, 1.513 | | the same order as bmake | unchanged |

- **These moves are below what five samples resolve.** In #3520's pair, disk.create's before-half spread was 15% and disk.unlink's 7%. The evidence that carries this change is the count: 22 acquisitions to 1 per walk, and 23 to 2 per create openat (the walk and `flags_at`). A miss under DEV-123(4) is the expected result here, and it does not make the PR a draft.
- **Not reached:** rows whose timed path walks no pathname (the memory, network, ssh, process.getpid and fork-exec rows, disk.fsync's sync loop and sequential's reads and writes on one open file).
- **What is left of openat's mount-table work:** `flags_at` asks by the resolved pathname after the walk, a different question from the walk's, and stays. The working directory's ancestry stays live (section 25.2). Both are candidates if a later profile shows them.

### 25.6 Predicted against measured (lane P, December 3)

The all-rows pair ran from frozen detached trees: `s1fix4-before-20261203` at main 368a0c72c (12:50 to 12:53 PM ET) and `s1fix4-after-20261203` at 2db0c5949 (12:53 to 1:00 PM ET). Each half had its own Linux run. The halves started at 1-minute loads of 7.92 and 6.29, and no restic process was running. Between the after half's Linux and Breenix guests the load reached 17.56, and the rig held the Breenix guest until 12:57 PM ET (load 8.46). Both halves are recorded in Vigil. The kernel is byte-identical at the PR head: the later merge of main (3d4073bdb) adds only a design document and a Python test.

| Row | Ratio before | Predicted (25.5) | Ratio after | Predicted drop (log) | Measured drop (log) | Verdict |
|---|---:|---:|---:|---:|---:|---|
| disk.create | 6.177 | 6.40 (from 6.427) | 6.595 | 0.0042 | -0.0655 | MISS (rose) |
| disk.unlink | 6.214 | 6.37 (from 6.412) | 6.273 | 0.0066 | -0.0094 | MISS (rose) |
| disk.walk | 1.733 | 1.78 (from 1.793) | 1.880 | 0.0073 | -0.0814 | MISS (rose) |
| disk.stat | 3.206 | 3.05 (unchanged) | 3.017 | 0 | 0.0608 | not predicted to move; fell |
| compile.bmake | 1.478 | 1.468 (unchanged) | 1.451 | 0 | 0.0184 | not predicted to move; fell |
| compile.bcc | 1.938 | 2.022 (unchanged) | 2.116 | 0 | -0.0879 | not predicted to move; rose |
| compile.bld | 1.486 | 1.490 (unchanged) | 1.489 | 0 | -0.0020 | unchanged |
| compile.bobj | 1.490 | 1.513 (unchanged) | 1.496 | 0 | -0.0040 | unchanged |

The geometric mean over 35 rows is 1.308 before and 1.305 after. As section 25.5 expected, the three forecast moves (0.45% to 0.7%) are far below these rows' within-half spreads: disk.create 13% and 11%, disk.unlink 6% and 3%, disk.walk 20% and 36%.

**Work count.** Each frozen tree took one profiled sample, after one warm-up, of small-files, walk and bcc. The runs are `s1fix4-workcount-before-20261203` and `s1fix4-workcount-bcc-before-20261203` at main, and `s1fix4-miss-20261203` and `s1fix4-miss-bcc-20261203` at the head. Each table cell is per tallied clean openat call (`open.*`):

| Case | Calls (main, head) | Mount-table acquisitions | Heap allocations | `sync` locks | IRQ-mask openings | preempt_disable |
|---|---|---:|---:|---:|---:|---:|
| small-files (create, stat, unlink) | 9,137, 9,065 | 22.84 to 2.09 | 71.28 to 71.09 | 28.37 to 28.24 | 158.7 to 155.8 | 26.58 to 26.28 |
| walk | 9,709, 9,686 | 28.78 to 2.13 | 66.48 to 66.62 | 33.61 to 33.72 | 147.4 to 147.5 | 31.19 to 31.32 |
| bcc | 355, 347 | 16.05 to 3.19 | 28.33 to 27.30 | 24.72 to 24.84 | 69.6 to 65.4 | 20.40 to 20.28 |

- The mount-table count falls as section 25.4 counted on the host (22 to 1 per walk, plus `flags_at`). Relative opens keep the live ancestry reads (section 25.2), so bcc keeps about 3 per call.
- The other counts move by at most 6% per call, in both directions across the three cases, with the call mix. The diff adds no heap allocation and no `sync` lock: the view takes the spin `MOUNT_TABLE` once and copies into stack arrays.
- The cached stat (`nfs.*`, small-files) takes the table 1.04 times per call, against 1.93 on main.

**Where the missed rows' time goes now** (profile at the head):

- **small-files** (disk.create, disk.unlink): 0.517 s window on 4 CPUs, 66% idle. openat takes 0.183 CPU-s and unlinkat 0.173, the BreenFS worker threads 0.263. openat's mean call is 23.4 µs (25.8 µs on main) and unlinkat's 19.0 µs (21.0 µs). The top kernel functions are `breenix_kmem_memcpy` 13.9%, heap dealloc 5.2%, BreenFS `OrderedMap::get` 4.0%, `schedule_from_kernel` 3.8%, the small-object allocator 3.7%, `span_allocate` 3.4% and B-tree `search` 3.2%. `walk_with_unlink` itself has 1.0%, and no mount-table function appears.
- **walk** (disk.walk): unlinkat takes 0.348 CPU-s and openat 0.124. openat's mean is 12.8 µs (13.5 µs on main) and unlinkat's 34.8 µs (39.1 µs). The top functions are `breenix_kmem_memcpy` 12.7%, `OrderedMap::range` 5.2%, heap dealloc 4.8%, the small-object allocator 4.7%, B-tree `search` 4.2% and `MountState::sweep_caches` 2.9%.
- The remaining openat and unlinkat cost is BreenFS edits, copies and heap traffic. The mount table no longer shows up in it.

**Rows over DEV-82(2).**

- **No added work: disk.create (+7.1% Breenix, Linux +0.3%) and disk.walk (+10.7% Breenix, Linux +2.0%).** Their within-half spreads, 13% and 11% for create and 20% and 36% for walk, are more than three times the 3% bar. DEV-187(5) therefore decides them by the work count above, which shows fewer mount-table acquisitions and no new work.
- **No added work: compile.rustc-vv** (ratio +4.6%, Breenix +4.5%, spreads 1285% and 2605%). The change reaches it only through pathname walks, and the count shows their work fell.
- **compile.bcc** (ratio 1.938 to 2.116; Breenix +26.2%, Linux +15.6%) has one sample per half, so it has no within-half spread.
  - Across the 20 halves recorded in Vigil from 7:57 PM ET on December 2 up to this pair, its ratio ranged from 1.856 to 2.053. The after half's 2.116 is above that range.
  - The bcc profiles, one sample each, ran back to back at 1-minute loads of 4.47 and 7.76 (7:57 to 7:59 PM ET). Main's took 19.58 s and the head's 15.98 s: single bcc samples move by about 20% in either direction with the host.
  - openat is 452 calls and 37.1 ms of main's 19.6 s, and 434 calls and 29.0 ms of the head's 16.0 s. bcc's time is user code (10.0 CPU-s at the head) and mmap and munmap (4.9 CPU-s).
  - The change can move bcc by at most its openat time, which is under 0.2% of the build. The count shows that time fell. The +26% Breenix move happened in the half where the host load reached 17, and the paired Linux build slowed 15.6% in that half.
- **Moved with Linux:** compile.bld (+7.5% Breenix, Linux +7.3%), compile.bmake (+29.9%, +32.3%), compile.bobj (+4.2%, +3.8%), compile.hello-object (+4.7%, +4.4%), process.fork-exec (+48.0%, +58.2%) and network.scp-download (+3.0%, +2.9%). Each paired ratio is flat or fell.
- **Not reached (DEV-114(1)):** network.tcp-host-to-guest (+7.0%, ranges disjoint, ratio 1.385 to 1.560) and network.tcp-guest-to-host (ratio +3.2%, Breenix +1.4%). disk.sequential-read's ratio rose 5.9% on a Breenix move of +2.4%, which is under the bar.

### 25.7 Review answer: the mount the syscall acts on (December 3)

The review of 8935b4c7f found two gaps in section 25.3's contract.

- **Critical: a mount published after the copy and before the crossing.** A walk that asked only the view gave the old table's answer, and the syscall then acted on it after the new mount was published. An O_CREAT|O_EXCL open of `/m/new` selected the directory below a new mount over `/m`, where main's live crossing selects the new mount (EROFS for a read-only one). An unlink edited the leaf below the cover.
  - Fix: the closing check no longer depends on a live read. So a walk answers, or lets the unlink callback edit, only when the table has not changed since its view.
  - `sys_open_from` reads the topology before it resolves and again after `flags_at`. If an edit landed in between, it resolves again before it creates or truncates anything, so the target and its mount flags come from one table.
  - What remains is the window between that last load and the filesystem's own edit. Main has the same window from its crossing to the edit. Closing it would mean holding the mount table across filesystem I/O, a lock-order change that this PR does not make.
- **Major: running out of restarts.** After 16 restarts, the last attempt's answer stood even when its view was stale, and the unlink callback ran on it.
  - Fix: a walk out of restarts fails with EAGAIN without calling the callback. This is the same bound and errno `sys_open_from` already uses for its own namespace contention. (DEV-234(2) replaced this outcome; see section 25.8.)
- **Deviation (DEV-39(2)):** section 25.2's live-read marks are removed. With the check unconditional, the marks no longer change any outcome of a walk, so they were dead state. The check is one lock-free load per walk, as in the marked case.
- **Checks** in `tools/vfs-host-tests/tests/name_cache.rs`, through a `cfg(test)` hook that runs a table change just after a view copy:
  - `a_mount_after_the_view_moves_the_create_and_the_unlink`: red at 8935b4c7f, where the create's walk selected the covered directory, (1, 16) against (2, 2).
  - `a_walk_out_of_restarts_neither_answers_nor_edits`: red at 8935b4c7f, which returned ENOENT for the retired mount.
  - `sys_open_from`'s topology check has no host check, because the syscall layer is not compiled into a host crate.

### 25.8 Out of restarts: main's live walk (DEV-234(2), December 3)

DEV-234(2) replaces section 25.7's EAGAIN. After 16 restarts, `walk_with_unlink` returned EAGAIN from open and unlink, and main's walk (0f5d81827) has no EAGAIN return.

- **The fallback.** A walk whose 17th view is also stale finishes on `NamespaceView::live()`. That view copies no entry. Each question reads the table when the walk asks it: the namespace root (`find_mount("/")` and `root_inode`, as `Mount::root()` reads them), each virtual cover, each cover and each filesystem. That is one acquisition per question, as in the walk before #3524. Its `stale()` is false, so the walk returns its own answer, and the unlink callback edits the mount that walk selected. The answer and the errors are those main's walk gives for the table it reads.
- **Cost.** The fallback runs only after 17 copied views have each gone stale, which takes a mount-table edit after each copy. With a stable table, a walk still takes the table once (`open_walks_read_the_mount_table_once` is unchanged and passes).
- **The view's fields.** `mount`, `root` and `topology` become private. `root()` and `stale()` answer for both kinds of view, so no caller reads a live view's placeholder fields. `cached_stat_from` reads them through `root()` and `stale()`, with the same results.
- **The residual window** between the walk's last read and the filesystem's own edit is main's, as section 25.7 records and DEV-234(3) accepts. The live walk reads each crossing when it reaches it, as main does.
- **Deviation (DEV-39(2)): `sys_open_from`'s last attempt.** #3524's topology check in `sys_open_from` retries inside the same 16-attempt bound, which ends in EAGAIN. Under churn that outlasts the bound, an open that main completes would still have returned EAGAIN after the walk's fix. The 16th attempt now skips that check and acts on its walk and `flags_at`, as main's attempt did. Attempts 1 to 15 keep the check. This applies DEV-234(2)'s outcome to the syscall's own retry; the syscall layer is not compiled into a host crate, so it has no host check. (Section 25.9 gives these retries their own budget and adds a host check.)
- **Check** (`tools/vfs-host-tests/tests/name_cache.rs`): `a_walk_out_of_restarts_finishes_on_the_live_table` replaces `a_walk_out_of_restarts_neither_answers_nor_edits`, which asserted the EAGAIN. A `cfg(test)` hook runs a table edit after each of 64 view copies, so each of the 17 copied views goes stale and the table holds still once the walk stops copying.
  - Open of `/m/leaf` while each copy is followed by an unmount of `/m` and a new mount over it: the answer is the leaf of the mount over `/m` when the walk ends.
  - Unlink of `/m/leaf` while each copy is followed by a mount and unmount elsewhere: the callback runs once, in the mount over `/m`; the leaf above the cover is removed and the leaf below it is kept.
  - Red at 055159992: the open returned `Err(11)` (EAGAIN).
- **vfs-host-tests build.** At 055159992 the crate did not compile: #3525's `recovery_step` check, compiled into it with `vfs.rs`, names `crate::test_image`, which only `breenfs-host-tests` declared (E0432). The crate now declares the same module and takes `breenfs-mkfs` as an artifact, as `breenfs-host-tests` does.
- **vfs-host-tests in a clean worktree (DEV-234(4)).** At 91dd45af1 the full crate ran 625 passed, 0 failed and 4 ignored (the opt-in BreenFS battery cases, whose run conditions name BreenFS node reads, lookup and readdir, which this change does not touch). `root_cost::testdata_root_cost_is_linear_and_unmount_releases_pages` passed. The worktree held no image file over 100 MB. That is consistent with #3524's attribution of its root_cost failure to a stray 352 MB image; this run did not reproduce that worktree's failure.

### 25.9 Review of the fallback (#3527, December 3)

The other-family review of a1897f8ac raised one Critical and one Major.

- **Major: mount churn spent a create race's attempts.** Main's `sys_open_from` retried only a create that lost a race (`EEXIST` without `O_EXCL`), up to 16 attempts, then returned EAGAIN. Section 25.8's topology retries spent the same 16 attempts, so churn on attempts 1 to 15 and one competing create on the 16th ended the open in EAGAIN where main opens the file the other create made.
  - Fix: `OpenRetries` (`kernel/src/fs/vfs/open_retries.rs`) holds the two budgets apart. A lost race keeps main's 16 attempts and EAGAIN. The topology check retries up to 15 times across the open, and after that the attempt acts on its walk as main's did. An open makes at most 31 attempts, so the syscall still returns to signal delivery.
  - The type is compiled into vfs-host-tests, which gives section 25.8's deviation the host check it lacked. Commit f7402f866 moved the old shared count into it unchanged.
  - Check: `topology_retries_leave_main_its_create_race_attempts` in `tools/vfs-host-tests/tests/name_cache.rs`. After 15 topology retries a lost race still retries, and races alone keep main's bound of 16 attempts. Red at f7402f866, where the race's retry after 15 topology retries was refused.
- **Critical, rebutted: a check made while a mount writer holds the table.** The review's case is a walk whose closing check runs after a writer has taken the mount table but before it advances the generation. The check passes, the writer publishes, and the unlink or the last open attempt edits below the new cover, where main's crossing would have waited and picked the new mount.
  - `topology_changed()` has 5 callers, 5 of 5 in `kernel/src/fs/vfs/mount.rs`: `register`, `register_with`, `mount`, the `/home` bind and `unmount`. Each of the 5 changes only the table it holds between taking the lock and that call, and touches no storage there: `register_with`'s callback "must not lock or access storage", and `unmount` drops the removed entry after the lock is released.
  - The table is read only under that lock. A reader that tries to take it while the writer holds it waits, then reads the new table and the advanced generation.
  - So a reader sees one of these 5 writers' changes only after its generation has advanced, and the change takes effect at that point. A walk whose check comes before the advance is the walk main gives when its crossing runs just before the writer takes the lock. That is the window section 25.7 records and DEV-234(3) accepts: the crossing comes before the writer, and the edit after it publishes.
  - A live read the walk makes during the writer's hold waits for the publication, and the walk's closing check after it sees the new generation and starts again.
  - `remount_read_only` changes a mount's flags without advancing the generation. The view copies no flags, and `flags_at` reads them live, so that writer cannot make a view stale.

## 26. Pinning the copy loops to a cache line (DEV-247(2), lane P, December 4)

DEV-247(1) traced the slab PR's disk.sequential-read rise to the copy-out block loop's place in its 64-byte line: 0x14 in the before tree, 0x38 in the after tree, with the read path byte-identical between them. This change pins that placement on main so an unrelated change to the text ahead of the uaccess section cannot move it.

### 26.1 The loops and where main puts them

- The ARM64 user copies (`kernel/src/syscall/userptr.rs`) move 64 bytes per pass in `.Lread_block` (copy-in: eight `ldtr`, four `stp`) and `.Lwrite_block` (copy-out: four `ldp`, eight `sttr`). Each loop is 17 instructions, 68 bytes.
- On the production kernel at main d9364b627, the copy-in loop starts at offset 0x3c in its line and the copy-out loop at 0x38.
- `breenix_kmem_memcpy` (`kernel/src/arch_impl/aarch64/mem_routines.S`) already starts with `.p2align 6`. Its loops sit at fixed offsets from that entry, so only a change to memcpy itself can move them. It is left as it is.

### 26.2 The change

- `.p2align 6` before `.Lread_block` and before `.Lwrite_block`.
- The head path's check (`.Lread_more`, `.Lwrite_more`) now branches to the loop with `b.hs` and to the tail with an unconditional `b`. The padding sits after that `b`, so no copy executes it. Before, a copy of 64 bytes or more fell through into the loop and the tail took the `b.lo`. Now the loop is the taken branch and a remainder under 64 bytes after the head costs one more instruction.
- The wide path's aligned-pointer branch (`b.eq`) and the tail's re-entry (`b`) already jump straight to the loop label.
- The fault tables are unchanged: the diff adds one `b` and the padding between `.Lread_more`/`.Lwrite_more` and the loop labels, and moves no global label to another instruction.

### 26.3 Check (check first)

`tests/arm64_copy_loop_alignment_test.py` disassembles the production kernel. It takes each loop's entry from the emitted code, as the target of the loop's own backward `b.hs` after `breenix_uaccess_load_block_end` and `breenix_uaccess_store_block_w7`. It requires both entries, and the `breenix_kmem_memcpy` entry, to sit at offset 0 of a 64-byte line.

- Red at main d9364b627: copy-in at 0x3c, copy-out at 0x38. memcpy is at 0x0.
- Green at the fix: 3 of 3 at 0x0.

### 26.4 Deviations from the ruling's wording

- The control tree 86bb2c69b placed the copy-out loop at 0x14 with `.p2align 6` and five executed `nop`s. This change puts both loops at 0x0, with padding no copy executes, because the ruling asks for alignment at the loop entry and executed padding would be work on each copy that enters through the head path.
- A 68-byte loop spans two lines at any start. At 0x0 only the closing `b.hs` is in the second line. Whether 0x0 reads as fast as 0x14 is what the interleaved sitting measures (26.5).
- The narrow routines' word loops (copies under 64 bytes, and the fix-up resumption) are not pinned. They are not on the read(2) or write(2) bulk path.

### 26.5 Measured

One interleaved sitting on frozen detached trees, before = main d9364b627, after = cd070eb7c (this change), in the order before, after, before, after. Each run is `--cases sequential,network` with 5 samples and its own Linux half. The runs started at 05:07, 05:11, 05:12 and 05:13 ET at 1-minute loads of 8.46, 8.66, 6.61 and 5.36, under the breenix-bench-sitting lock, with no restic running. The rig kernels read back 0x3c/0x38 (before) and 0x0/0x0 (after) on the check in 26.3.

Pooled medians over 10 samples per tree, with the after/before change:

| row | Breenix before | Breenix after | Breenix change | ratio B/L before | ratio B/L after | ratio change |
|---|---:|---:|---:|---:|---:|---:|
| disk.sequential-read | 0.0763 s | 0.0749 s | -1.74% | 1.725 | 1.662 | -3.65% |
| disk.sequential-write | 0.5513 s | 0.5551 s | +0.69% | 1.541 | 1.632 | +5.88% |
| network.scp-download | 0.1673 s | 0.1671 s | -0.12% | 1.596 | 1.652 | +3.49% |

- In 3 of 3 rows the after range overlaps the before range, and no Breenix median rises by more than 3%. By DEV-82(2), no row is slower.
- The two ratio rises come from the Linux halves: Linux's pooled medians fell 4.90% (sequential-write) and 3.49% (scp-download) while Breenix's moved +0.69% and -0.12%. Sequential-write's first before run had Linux at 0.5364 s against 0.3367-0.3428 s in the other three runs.
- By pair, Breenix's after/before change is: sequential-read -8.13% and +0.30%; sequential-write -16.03% and +0.40%; scp-download +3.37% and +1.19%. In scp-download's first pair the after range (0.1330-0.2800 s) contains the before range (0.1670-0.1787 s).
- The sitting does not show 0x0 reading slower than main's 0x3c/0x38 on the copy-heavy row (sequential-read). It does not show a gain past the host's noise either.

## 27. The ARM64 BreenFS stack budgets walk the call graph (DEV-260(1), December 4)

`tests/arm64_breenfs_boot_stack_test.py` has three budgets: early recovery and single-root recovery on the 64 KiB boot stack, and publication on the commit worker's 128 KiB stack. At 5d64203e6 each one summed a fixed list of frames. Lane P built the call-graph walk on the slab branch (d6b680b37 and e407c65b5, recorded there as plan §24.10 detail 28 in b68e69352). DEV-260(1) lands it on main as its own test-only PR, without the slab change.

**The lists on main's kernels.** In main's production and profile ARM64 kernels, LLVM inlines `recover_detailed`, `recovery_service::evaluate` and `FrozenCommit::prepare`. Both boot budgets therefore stop with "expected one symbol for ...recover_detailed" before they read a frame. The publication list still passes, but it reads 83,856 bytes because it misses the three frames that 0dc9c767f put between its entries: `commit_generation_up_to`'s closure, `checkpoint::with_source` and `commit_generation_attempt` at 39,888 bytes (production).

**The walk.** Each budget takes the heaviest direct-call (`bl`) chain from its root to its leaf in the disassembly. The root is `kernel_main_linked` for the boot budgets and `commit_due` for publication. Each leaf list gives the leaf and the caller it may be inlined into, deepest first:

- early recovery: `recover_capped`, then `recover_detailed`;
- single-root recovery: `FrozenCommit::prepare`, then `recovery_service::prepare`;
- publication: `SpaceState::try_clone`.

Main's reserves are unchanged: 272 bytes for the IRQ save, plus 16 KiB below `FrozenCommit::prepare` for the single-root budget, and 4 KiB for publication.

**Measured at 5d64203e6** (bytes used including the reserve; one run of each check per kernel; kernels built from this branch, whose diff touches no kernel input):

| Budget (stack) | Main's list, production | Walk, production | Main's list, profile | Walk, profile |
|---|---:|---:|---:|---:|
| Early recovery (65,536) | raises, no reading | 15,376 | raises, no reading | 15,344 |
| Single-root recovery (65,536) | raises, no reading | 54,880 | raises, no reading | 54,624 |
| Publication (131,072) | 83,856 | 124,000 | 83,856 | 124,032 |

The closest margin is publication on the profile kernel, 7,040 bytes below 131,072. #3567 (shrinking those frames) stays open.

**Deviation (DEV-39(2)).** Main has no §24.10, so the slab branch's detail 28 lands here as its own section.

## 28. K4 ordered VMA index (December 6)

The VMA index keeps the descending iteration order and reserves space before
publication. It stores running AS and DATA VMA totals and detaches a contiguous
run in logarithmic time before visiting the mappings it removed. The existing
placement index and page-table work retain their own accounting and costs.

The ARM64 compile sitting uses one bcc sample per guest in each pair via
`--bcc-each-pair` because the default rig schedule samples bcc only in the
first pair.

The profile prediction is lower bcc munmap mean and mapping CPU share. The
paired predictions are bcc 1.33–1.50, bld around 1.30, bobj around 1.40 and
bmake around 1.26, given the recorded baselines of 1.98, 1.52, 1.52 and 1.50.
Each row needs separated 95% paired-median bootstrap intervals to count as a move.

The profile and paired sitting used `b1d3991b3`, which has the same kernel
and rig code as the final revision with the host accounting fixture updates.

## Appendix: artifacts

Under `~/Library/Caches/fastr-rollout/2026-12-01/phase3-attrib-out/`:

- `breenix/` (profile, per-row `report.json`)
- `linux/` (black box)
- `bench-show.json` and `pair-rows.json` (Vigil)
- `plan-work/`:
  - `history.py` (ratio history)
  - `model.py` and `model-out.json` (ranking)
  - `rowtables.py` (per-row tables)
  - `build.py` (this document)
