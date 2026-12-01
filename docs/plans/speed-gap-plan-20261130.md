# Box-speed gap plan: ARM64 QEMU, Breenix against Linux

30 Nov 2026, written 9:05 to 9:25 AM ET, under rulings DEV-121(3c) and DEV-27(4)d.

**This document is a plan. It changes no code.** It attributes each of the 23 bbench rows that run more than 2× slower than Linux to the Breenix mechanism that costs the time. It then ranks the fixes by how far each one lowers the geometric mean of the 31 row ratios, per hour of work. Each ranked fix carries a predicted ratio. Lanes can check their before/after pairs against these predictions (DEV-121(4)).

## 1. Summary

- **Rows.** The newest paired ARM64 QEMU series, `e3-8b-after-20261130` (kernel 2143c8bf, 8:09 AM ET), has 31 rows that both systems measured. Their geometric-mean Breenix/Linux ratio is **5.23×**. 23 rows are over 2×. 22 of them have a Breenix profile; `network.scp-upload` (2.0009×) does not (section 2).
- **Five findings carry most of the gap.** Each is confirmed in code or in the shipped binary; the ledger records no earlier attribution of any of the five:
  1. **The ARM64 kernel's `memcpy`, `memmove` and `memset` copy or set one byte per loop iteration.** In the profiled kernel ELF, `memcpy` is seven instructions: `ldrb`, `subs`, `strb`, `b.ne`. These routines come from `compiler-builtins-mem` built for `aarch64-breenix-kernel.json`, whose features are `+strict-align,-neon` (line 15). One of the three is the first or second kernel function in 16 of the 22 profiled rows. They are page zeroing in faults, VMA shifting in mmap and munmap, B-tree node copies in BreenFS, and the copies in read and recv.
  2. **The toolchain's shared `libc.so` predates the allocator fix.** `userspace/programs/build.sh:246-247` copies the pinned K5 `libc.so` (built 27 Nov 04:11 ET, SHA-256 572bc860…) into the image; it does not build one. Its `alloc_cache::take` still issues `getpid` (`mov w8, #0xac; svc #0` at 0x6eebc), and under contention it returns no block, so `malloc` falls back to a private `mmap`. The fixes that removed both landed in source later the same day: the futex wait at 4:26 PM ET (e31394b91) and the end of the getpid at 8:22 PM ET (67ceb249d). The static bbench links `libc.a`, which has the fixes; its malloc-1t row went from 181× to 3.9× in the series at 7:59 PM ET that evening, and reads 3.2× now. rustc, cargo and LLVM load the K5 `libc.so` and so do not have it. yes-release makes **6,710,079 getpid calls and 89,310 mmap calls** where Linux makes 20 and 581.
  3. **Each return from a syscall or exception zeroes 1 KiB through that byte-loop `memset`.** `check_need_resched_and_switch_arm64` (`context_switch.rs:5257`) calls `drain_deferred_fault_sigsegv_exits` (`process_task.rs:1496-1509`) unconditionally. That function builds a zeroed `[[u64; 16]; 8]` (`bl memset` with 1024 bytes in the binary), drains 8 rings and takes a spin lock with IRQs masked. getpid's 0.54 µs against Linux's 0.105 µs is this, plus the bookkeeping beside it.
  4. **fork, exec and exit write records to the serial console synchronously.** exit_group's samples are 82% `serial_line::emit`, and exec's are 77% `console::records::log_bytes_at`. That is about 1.1 ms of fork-exec's 1.6 ms per child.
  5. **BreenFS computes CRC-32C one byte at a time, twice per written block.** This is in `crc32c.rs:29-33`, called from `ops.rs:2531-2533` and again from `commit.rs:364-376`. It is 66% of the commit worker's 5.57 CPU-s in sequential-write, and that worker is the row's bottleneck.
- **The ranked plan.** The first five fixes are F2 (kernel mem\* routines), F1 (ship the current libc as `libc.so`), F6 (E3-11 lazy mmap with fault-around), F4 (no synchronous records on fork, exec and exit) and F5 (hardware CRC-32C). Together they take **35 hours** and are predicted to bring the geometric mean from 5.23× to **2.94×**. The whole list of 16 fixes predicts **1.79×** (section 6).
- **What the profile shows will not move a row** is listed in section 8: E1's out-of-memory follow-ups, E2.10b-f, E3-8b, E3-13/14, E4.4-4.6, E6, E9.4-9.7, #3380 and the DEV-114(2) noise item.
- **The answer to DEV-122(2):** E3-8b's mechanism is not on the path of any of the top ten ranked fixes. #3396 waits, as section 8 explains.

## 2. Inputs, coverage and method

| Input | Where | Coverage |
|---|---|---|
| Breenix profile (DEV-121(3a)) | `out/breenix/SUMMARY.md`, per-row `profile.bin`, `receipt.json`, `report.md` | Run `prof-rows-20261130b` at 0f049ee91, 8:55 AM ET. 22 of the 23 rows over 2×, with 0 dropped samples. `network.scp-upload` is missing because its ratio was 2.000896×, and the instrument's row list did not include it. |
| Linux black box (DEV-121(3b)) | `out/linux/SUMMARY.md` and per-row `strace.txt`, `perf.txt` | 23 of 23 rows, scp-upload included: one plain run, one `strace -c -f` run and one `perf stat` run each. Hardware counters were unsupported in the guest. |
| Ratio history | `vigil-cli breenix bench show` (read at about 9:10 AM ET), and the series files in `~/Library/Caches/breenix-devbox/bench-series/` | 147 series; the ARM64 QEMU pairs give each row 63 to 86 paired points (`out/gapplan/history.txt`) |
| Source | worktree at origin/main a419a756e (the profiled 0f049ee91 adds only the profiler) | The kernel, libc, ld-breenix, the rig and the build scripts |
| Shipped binaries | `out/breenix/kernel-aarch64-profile` and `~/Library/Caches/breenix-e25/ak5/shared-libc/libc.so` | Disassembled with the pinned toolchain's `llvm-objdump` |

New analysis for this plan, read-only and written under `out/gapplan/`:

- `xtab.py` splits each dump's samples by syscall or fault context and lists the top kernel functions in each.
- `memshare.py` gives each context's share of samples in `memcpy`, `memmove` and `memset`.
- `history.py` builds each row's ratio history.
- `model.py` holds the ranking model.
- `libc-so-k5.disasm.txt` is the disassembly of the shipped `libc.so`.

No QEMU was started for this plan, and no series was recorded.

How to read the numbers:

- **Sampling skid.** A timer sample cannot fire while IRQs are masked. Time spent in a masked section is therefore charged to the first instruction after the unmask: `[entry/exit path, IRQs masked]`, `pay_owed_wakes` (it runs right after an IRQ-safe unlock), `handle_irq` and `aarch64_ret_to_kernel_context`. A high count on one of these means a long masked section just before it, not slow code in it.
- **Windows.** One profiled window covers a whole bbench case, with its setup and cleanup. small-files is shared by create, stat and unlink; sequential by write and read; file-map by the three driver rows; and rustc-version by rustc-vv and first-output. For narrow rows (walk, fsync, driver-mmap), the row's own syscall rows are the attribution, not the window's split.
- **Context switches are not comparable.** Breenix counts switches on its 4 CPUs, kernel threads included. Linux's `perf stat` counts the measured task.
- **One profiled sample per row,** after one warm-up. Profiled time is 0.79× to 1.16× the unprofiled median for each of the 22 rows. The kernel ELF has no DWARF, so attribution stops at function level; the file and line references below come from reading the code.

## 3. The 31 rows: ratio now and history

| Row | Breenix | Linux | Ratio now | First (27 Nov) | Best (series) | Over 2× |
|---|---:|---:|---:|---:|---|---|
| `memory.driver-mmap` | 0.0001738 s | 9.99e-07 s | **174×** | 269,220× | 136× (e3-10-after-20261130) | yes |
| `disk.unlink` | 2.25 s | 0.02689 s | **83.7×** | 49.1× | 41.0× (e1-9-before-c071520d-20261128) | yes |
| `disk.stat` | 0.3809 s | 0.005144 s | **74.1×** | 81.1× | 44.5× (e3-4-after-b33f45d5-20261128) | yes |
| `memory.malloc-4t` | 185.5 ms | 6.165 ms | **30.1×** | 758× | 19.9× (e9-1-before-20261127) | yes |
| `disk.create` | 0.9093 s | 0.04157 s | **21.9×** | 32.9× | 20.2× (e3-8-diag-v3-20261129) | yes |
| `disk.sequential-write` | 6.15 s | 0.4255 s | **14.5×** | 28.0× | 14.5× (e3-8b-after-20261130) | yes |
| `compile.yes-dev-box` | 1.467 s | 0.123 s | **11.9×** | 34.0× | 11.2× (e3-10-r2-before-20261130) | yes |
| `process.rustc-first-output` | 0.02547 s | 0.002626 s | **9.70×** | 83.4× | 8.67× (e3-9-r2-before-2-20261130) | yes |
| `compile.rustc-vv` | 0.02982 s | 0.003143 s | **9.49×** | 70.9× | 8.50× (e3-7-before-20261128) | yes |
| `disk.fsync` | 4.815 ms | 0.5418 ms | **8.89×** | 8.34× | 2.46× (disk-rca-review-20261128) | yes |
| `process.fork-exec` | 1.625 ms | 0.1936 ms | **8.40×** | 12.1× | 6.80× (e3-9-r2-after-1-20261130) | yes |
| `disk.sequential-read` | 0.3344 s | 0.0428 s | **7.81×** | 89.5× | 7.35× (e3-8-latch-after-20261130) | yes |
| `compile.cargo-noop` | 0.04339 s | 0.00575 s | **7.55×** | 67.6× | 6.33× (e3-6-after-20261128) | yes |
| `disk.walk` | 0.009335 s | 0.001238 s | **7.54×** | 6.11× | 5.18× (e2-5x-after-20261128) | yes |
| `compile.yes-release` | 7.327 s | 1.041 s | **7.04×** | 15.0× | 6.18× (e3-7-after-20261128) | yes |
| `compile.hello-object` | 0.05151 s | 0.008925 s | **5.77×** | 45.5× | 5.73× (e3-6-after-20261128) | yes |
| `process.getpid` | 542.5 ms | 105.3 ms | **5.15×** | 4.30× | 4.22× (dev54-revert-20261128) | yes |
| `memory.malloc-1t` | 17.3 ms | 5.404 ms | **3.20×** | 179× | 2.70× (e9-1x-before-20261128) | yes |
| `memory.driver-map-touch` | 0.005004 s | 0.00168 s | **2.98×** | 157× | 2.32× (e3-8-after-20261129) | yes |
| `memory.driver-touch` | 0.004835 s | 0.001679 s | **2.88×** | 3.01× | 2.21× (e3-8-after-20261129) | yes |
| `memory.anonymous-touch` | 0.08375 s | 0.03465 s | **2.42×** | 2.28× | 1.99× (e3-3-after-cb6e3938-20261128) | yes |
| `network.tcp-host-to-guest` | 487.4 MB/s | 1001 MB/s | **2.05×** | 11.2× | 1.32× (e3-4-before-dfe80725-20261128) | yes |
| `network.scp-upload` | 0.1634 s | 0.08165 s | **2.00×** | 2.15× | 1.50× (e10-6-main2-20261129) | yes |
| `network.scp-download` | 0.1833 s | 0.09976 s | **1.84×** | 2.87× | 1.56× (e10-6-head4-20261129) | no |
| `network.tcp-guest-to-host` | 316.5 MB/s | 386.4 MB/s | **1.22×** | 6.17× | 1.17× (e3-10-before-20261130) | no |
| `ssh.hmac-sha256-o3` | 337.7 MB/s | 352.9 MB/s | **1.05×** | 1.12× | 1.03× (e3-8-after-20261129) | no |
| `memory.copy-bytes` | 0.0191 s | 0.01878 s | **1.02×** | 1.02× | 0.92× (rig-iso-20261128) | no |
| `ssh.hmac-sha256-oz` | 343.6 MB/s | 345.2 MB/s | **1.00×** | 1.07× | 0.98× (e3-8b-before-20261130) | no |
| `ssh.aes256-gcm-o3` | 99.94 MB/s | 100.2 MB/s | **1.00×** | 1.04× | 0.99× (e3-10-r2-before-20261130) | no |
| `ssh.aes256-gcm-oz` | 73.59 MB/s | 72.69 MB/s | **0.99×** | 1.06× | 0.98× (e3-8-before-20261129) | no |
| `ssh.round-trip` | 0.02043 s | 0.05449 s | **0.37×** | 0.62× | 0.28× (e10-5-after-20261128) | no |

What the history says (series times are UTC in the files and ET here). The compile and process rows last moved on 28 Nov at 7:12 PM ET (`e3-6-after-20261128`), when E3-6 (the FileCache) landed: rustc-vv went from 498× to 9.1×. Since then they have sat between 6× and 12×. Two rows have regressed, and nobody owns either:

- **disk.unlink** read 45× to 66× in the 11 series between 2:15 PM and 9:00 PM ET on 28 Nov, ending at `e3-7-after` (ebbb15e4, 64.8×).
  - The next full series, `boot-fix-after-20261129` (d2a66364, 6:03 PM ET on 29 Nov), read 98.7×.
  - Since then, 24 of 26 series have read 72× to 95×; the other two are diagnostic builds, at 304× and 306×.
  - The range ebbb15e4..d2a66364 holds 255 commits and 17 merged PRs. Three of them change BreenFS's `vfs.rs` and `txn.rs`: #3353 (E3-7), #3356 (E1-15, out-of-memory handling; 406 lines of `vfs.rs`) and #3362 (E1-15b, reservations; 1,272 lines of `vfs.rs`).
  - One A/B pair on the small-files case only, the 6a43c3373 merge against c815da40d, then a split of the culprit range, would settle which PR it is.
- **disk.fsync** read 4× to 7× from 28 Nov to this morning; its single best was 2.5× (`disk-rca-review-20261128`). It read 7.6× at `e3-8b-before` and 8.9× at `e3-8b-after` (DEV-122). This row moves about 33% on identical inputs (DEV-114(2)).

## 4. The mechanisms, attributed code-first

Each mechanism has an ID that the per-row sections and the fix list refer to.

### M1. Byte-loop kernel `memcpy`, `memmove` and `memset`

- **Where.** `aarch64-breenix-kernel.json:15` (`"features": "+v8a,+strict-align,-neon,-fp-armv8"`), built with `-Z build-std-features=compiler-builtins-mem` (the build in CLAUDE.md and RIG.md). In the profiled ELF, `memcpy` at 0xffff000040bef700 is a 7-instruction loop with one `ldrb` and one `strb` per iteration. `memset` stores 2 bytes per iteration, and `memmove` is a byte loop as well.
- **Evidence.** These three functions are the top kernel functions in most rows (`out/gapplan/memshare.txt`):
  - 87% of `read`'s samples in sequential-read, so 1 GiB is read at about 3.2 GB/s;
  - 48% of anonymous-fault samples (`memset` zeroing a 4 KiB frame);
  - 41% and 49% of `mmap` and `munmap` samples in yes-release (`memmove` shifting the VMA `Vec`);
  - 47% of `openat` and 56% of `newfstatat` samples in small-files (B-tree node copies);
  - 38% of the commit worker in fsync;
  - 19% of `recv_from`.
- **User space is not affected.** `memory.copy-bytes` (libc's user `memcpy`) is at 1.02×.
- **Closing design.** Hand-written AArch64 routines that align the destination and then move 16 bytes per `ldp`/`stp` pair, unrolled to 64 bytes. They use `DC ZVA` for aligned zeroing when `DCZID_EL0` allows it. Overlap-correct `memmove` runs backwards when it must. Unaligned source loads are handled explicitly, so the routines stay correct under `+strict-align`. The routines are general AArch64 code, and they need no SIMD, so the kernel stays soft-float. Host property tests cover each source and destination alignment (0 to 15) and each length class against a reference copy.
- **As built (F2), deviations from this design (DEV-39(2)):**
  - The byte loops in the shipped kernel were the `rlibc` crate's strong `memcpy`, `memmove`, `memset` and `memcmp` (`kernel/Cargo.toml`, an ARM64-only dependency, and `extern crate rlibc` in `main_aarch64.rs`); compiler-builtins' copies are weak and were not linked. F2 removes `rlibc`, because two strong definitions cannot both link. `memcmp` and `bcmp` now come from compiler-builtins-mem, which the ARM64 kernel builds pass (53 of 53 kernel `build-std` sites in `run.sh`, `scripts/`, `docker/`, `xtask/` and `userland/bbench/` pass it).
  - The destination is aligned to 8 bytes, not 16: an 8-byte-aligned `ldp`/`stp` of two X registers is aligned for `+strict-align`, and the hot callers (page zeroing, B-tree nodes, page-cache copies) are page-aligned anyway.
  - When the source and destination differ modulo 8, the source is read as aligned words and each stored word is merged with two shifts, so no access is unaligned. A word is read only if it holds a byte of the source.
  - Lengths under 16 bytes copy one word when both pointers are 8-byte aligned and bytes otherwise.
  - T4 (§7) times the old byte loops in the same boot, kept as `breenix_kmem_ref_*` for that purpose only, instead of in a separate boot of the old kernel.
  - The firmware framebuffer keeps byte accesses: `init_gop_framebuffer` registers its window with `mem_routines::register_aperture`, and a `memcpy`, `memmove` or `memset` range that touches it takes the byte loop. The reason: the console, the boot shadow copy and `BufferMut`'s slice operations reach that PCI aperture through these symbols. Parallels maps it partly Device (`parallels-loader/src/page_tables.rs:400-414`), where `DC ZVA` faults (Arm ARM, DC ZVA). The routines' wide paths and `DC ZVA` are for Normal memory only.

### M2. A stale toolchain `libc.so`: getpid per malloc, and mmap when contended

- **Where.**
  - `userspace/programs/build.sh:246-247` copies `BREENIX_KD_LIBC_INPUT` to `kd/aarch64/libc.so`.
  - `scripts/boot-interactive.sh:443` and `userland/bbench/rig.py:1216-1217` default that input to the K5 cache's `shared-libc/libc.so`.
  - That file, the image's `/lib/libc.so` (build.json SHA-256 572bc860…), was written 27 Nov at 04:11 ET.
  - Its `_ZN1c6stdlib11alloc_cache4take…` begins with `mov w8, #0xac; svc #0` (getpid). When the owner word holds this pid, it returns null, and the caller maps a private region.
- **The fix exists in source.**
  - `alloc_cache.rs:69-104` takes the owner ID from the thread descriptor (`pthread.rs:545-558`, no syscall) and waits on a futex.
  - It landed on 27 Nov between 4:26 PM ET (e31394b91, the futex wait) and 8:25 PM ET (134896393); 67ceb249d (8:22 PM ET) removed the getpid.
  - The KD build in the profiler worktree (8:55 AM ET today) has the same SHA-256 as the K5 file. `git log` shows no commit that changes the pin since then.
- **Evidence (Breenix's count against Linux's):**

  | Row | getpid | mmap | munmap |
  |---|---:|---:|---:|
  | yes-release | 6,710,079 against 20 | 89,310 against 581 | 88,218 against 283 |
  | yes-dev-box | 1,635,630 against 18 | 13,526 against 591 | |
  | cargo-noop | 36,425 against 14 | | |
  | hello-object | 22,892 against 2 | | |
  | rustc-vv | 9,440 against 0 | | |

  - getpid alone is 8.25 of yes-release's 20.16 busy CPU-s, and 2.41 of yes-dev-box's 3.79.
  - The fallback mappings feed 169,459 anonymous zero-fill faults in yes-release, at a mean of 38.7 µs each. Faulting threads wait on mmap and munmap in the same address space: the fault samples are in the `park_core::wait`, `commit_loop` and `end_wait` paths.
- **Closing design.**
  - The image's `libc.so` is built from the measured commit, by the same E6 runtime staging that builds `libc.a` (`scripts/stage-e6-runtime.py --shared-libc`).
  - The K5/K7 pin records take its new digest.
  - A host check fails when the staged `libc.so` and `libc.a` come from different source trees, so the two cannot drift apart again.
  - F1 uses the image builders' existing `--kd-libc` path against the same checkout as the ordinary static build and checks the resulting DSO at image staging, because the current boot paths use KD and the K5/K7 digests record historical link inputs.
  - The ARM64 ext2 checks compare `/lib/libc.so` to the KD build's SHA-256 because the K5/K7 digest identifies the ABI reference used for linking.

### M3. Per-return bookkeeping on each syscall and exception

- **Where.**
  - Return: `syscall_entry.S:218-260` calls `check_need_resched_and_switch_arm64` (`context_switch.rs:5250`). Before any test of pending work, that function calls:
    - `irq_mask_account::opened`;
    - `drain_deferred_fault_sigsegv_exits` (`process_task.rs:1496-1509`), which zeroes 1 KiB through M1's `memset`, drains 8 per-CPU rings and takes `DEFERRED_FAULT_EXIT_OVERFLOW` with IRQs masked;
    - `note_scheduling_epoch`, a `DEFERRED_REQUEUE` swap and `exit_switch_for`;
    - the signal check, which reads the current thread under the run-queue lock.
  - `aarch64_resume_user_time` → `resume_user_time` (`thread.rs:1393-1402`) → `update_timer_cpu` (`thread.rs:1169-1192`): a compare-exchange loop, `monotonic_micros`, and two shared `fetch_add`s.
  - Entry: `handle_el0_syscall` (`syscall_entry.rs:129-172`) runs `trace_entry`, `KillCustody::enter_syscall_as` (575 samples in yes-release) and `park_core::enter_syscall`.
- **Evidence.**
  - getpid's timed handler is 9 ns per call. 2,066 of the row's 2,494 samples fall in the masked entry and return path.
  - Breenix takes 542.5 ms for 1M calls; Linux takes 105.3 ms.
  - The 28 Nov note `~/Library/Caches/fastr-rollout/2026-11-28/ap-getpid/a-candidates.md` lists seven smaller per-return candidates. Its candidate 1 was fixed by #3306.
- **Closing design.**
  - One per-thread pending-work word, which a producer sets (deferred exits, signals, reschedule, accounting events). The return path tests it with one load and does the slow work only when a bit is set.
  - CPU time accounted from CNTVCT deltas into per-thread plain fields at the user/kernel transition, folded into shared counters at tick or exit.
  - This is E9.3's "deferred work and the nesting word", extended to the return path.
- **As built (F3), deviations from this design (DEV-39(2)):**
  - The pending-work word is per CPU (`arch_impl/aarch64/return_work.rs`), not per thread, because the work it gates belongs to no returning thread: a deferred fault exit is drained by whichever CPU returns, and a deferred requeue belongs to the CPU that stored it. A fault exit's producer sets the bit in each CPU's word (`post_all`), so the first CPU to return drains the rings, as the unconditional drain did; the requeue's producer sets only its own CPU's bit. The return path reads its word with one load and does not write it when no bit is set.
  - Signals and reschedule keep the tests they had: the per-thread `ThreadSignals::return_work` flag and `needs_return_check` (E2.9) for signals, and the per-CPU need-resched flag. T3 measured those checks at 2.0 ns and 1.1 ns, each already one load, so folding them into the new word would change the signal and scheduler interfaces for no measured cost.
  - CPU-time transitions post no accounting event: a transition writes only the thread's own kernel-mode word (`ThreadSignals::kernel_mark`, one load and one store), and `Thread::update_timer_cpu` charges the shared user and system counters at a tick, a switch, a CPU-time read or the exit, splitting the charged interval by the kernel-mode ticks inside it.
  - After the #3412 review, the run interval is stamped in counter ticks rather than microseconds, the kernel-mode ticks are one word (the open stretch's start less the closed total, or the total), and one charger at a time per thread ends the interval and claims its kernel-mode ticks (`ThreadSignals::charge_run`, a flag taken with interrupts masked that nests no other lock; a charge that finds it held is skipped, and only the interval's stop and start wait). Reason: a microsecond stamp against tick-precise kernel time, and an interval claim separate from the kernel-tick claim, let racing or sub-microsecond charges count kernel time as user time.
  - The scheduling epoch stays on each return: it is the per-CPU quiescent mark that reclamation waits for, and a CPU that only made syscalls would otherwise hold reclamation off until its next interrupt. Its read-modify-write becomes a load and a Release store by the CPU that owns the epoch, on a cache line of its own; boot tests that advance other CPUs' epochs add to a separate counter, which `RetirementSnapshot::capture` sums in.
  - Tracing: `trace_entry`'s per-CPU `SYSCALL_TOTAL` count is kept (it feeds `/proc/trace/counters`, and `tracing/` is outside this lane). Two shared-line read-modify-writes on each syscall now sit behind a load: the first-syscall marker's swap (`EL0_CONFIRMED`) and `trace_exec`'s index once its 256 entries are full.

### M4. Synchronous console and serial records on process lifecycle paths

- **Where.** The ARM64 log level is Info (`serial_aarch64.rs:192`), and the paths below write synchronously:
  - `exec_process` writes ten Info records per exec (`process/manager.rs:5799-6111`, for example `"exec_process [ARM64]: Creating new page table..."`), and `sys_execv` adds more (`syscall/handlers.rs:2047-2271`).
  - Child termination writes two Info records (`signal/delivery.rs:2062`, `2122`).
  - fork writes nine single-character serial breadcrumbs (`syscall_entry.rs:1163-1284`).
  - Each record goes to the PL011 a byte at a time, and to the console record store. The console's render thread then draws it (`console::raster::draw_row`, `graphics::boot_producer::matches` on kernel thread 10 in the profiled rows).
- **Evidence.** fork-exec: 82% of exit_group samples are `serial_line::emit` and 77% of exec samples are `log_bytes_at`. exec's mean is 677 µs. 0.071 CPU-s of exit_group over 101 children is about 0.70 ms each.
- **Closing design.**
  - Lifecycle events become trace events and counters (`kernel/src/tracing/`).
  - The kernel log sink becomes asynchronous: a per-CPU ring drained by a kernel thread, with only panics written synchronously. No syscall path then waits on a UART.
  - Boot and gate markers that tests read stay as they are. The PR lists each marker it removes, with a search of the gate scripts for it.
- **As built (F4), deviations from this design (DEV-39(2)):**
  - What a fork-exec child wrote, read from the F2-after rig serial (`f2-kmem-after-20261130`): twelve breadcrumbs (`F123456789SC`), not nine; `sys_exec_aarch64`'s Info record (about 110 bytes, also drawn on the console); and at exit the `[syscall] exit` diagnostic and the ASID census (about 160 bytes). `exec_process` in `manager.rs` is not on the user exec path (its callers are `test_exec` and the teardown oracle), so it is left alone; ARM64 user exec is `exec_process_with_argv`, whose three Info records are demoted to Debug with `sys_exec_aarch64`'s. x86-64's `sys_execv` Info records (five) and the deferred parent notification's two are demoted to Debug too.
  - No drain thread is added; the exit line waits in one of 32 fixed slots (`serial_line::lifecycle_diagnostic`) and drain points capture it into the kernel log. At the default level the lifecycle records write nothing to the UART: the fork breadcrumbs are written only at the Debug level, and then only if the UART is free (`serial_line::breadcrumb`, `try_write`), none inside fork's PROCESS_MANAGER hold; the `[syscall] exit` line goes to the kernel log (`/proc/kmsg`, where `suite_console` reads it) and to serial only at the Debug level. The exit posts its line without the UART ticket and captures it at once if the UART is free; otherwise the next logged record, the idle loop or a `/proc/kmsg` read captures it (`capture_pending_exit_lines`). Only the 33rd waiting exit waits for the UART, and captures all of them; a line the capture rings still refuse goes to serial, as before F4. The reason for drain points rather than a thread: the line goes to the kernel log only, a memory copy, so a thread would add a wake per exit for no UART work. The slots stand in for the design's per-CPU ring as one shared set, because the kernel log ring they feed has a single producer. claim-lint:ok: `serial_lifecycle_exit_waits_on_no_uart_owner`, `serial_lifecycle_exit_line_survives_a_busy_capture`, `serial_lifecycle_full_exit_queue_waits_once` and `serial_lifecycle_debug_breadcrumb_waits_on_no_owner` in tests/fixtures/serial_line_cases.rs, and `an_owned_capture_is_refused_whole_while_another_cpu_is_capturing` in tests/uart_owner.rs.
  - The ASID census, which the strict and production-profile gates read on serial, is coalesced, not queued: an exit counts an ask (`ttbr0::asid_census_due`), and the line, composed from the counters when it is written, goes out ahead of the next record any writer puts on the UART (logged, raw, emergency, IRQ-masked, terminal, or a breadcrumb) and from the idle loop when no record comes. The asks count as answered only once the census is on the wire, so a writer that skips an owner stalled before its census writes one itself. The composer formats nothing and indexes nothing that can panic, which keeps it on the lockup report's path. Census lines are fewer. One format serves both census paths (`compose_asid_census`). claim-lint:ok: `serial_lifecycle_census_precedes_the_next_record`, `serial_lifecycle_census_precedes_every_writer`, `serial_lifecycle_idle_loop_writes_a_due_census` and `serial_lifecycle_census_survives_an_owner_takeover` in tests/fixtures/serial_line_cases.rs.
  - The signal-death line (`[signal] Process N ... terminated by signal`) is written once per process: `scripts/run-arm64-boot-test.sh` reports it. A thread row that a group exit killed (SIGKILL, the group's status set, not the group leader) writes none; the F4 after half's serial had 126 such per-thread copies. claim-lint:ok: `test_group_peers_write_no_signal_death_line` in tests/lifecycle_records_test.py.
  - Kept synchronous: two once-per-boot lines, the first exec commit's `[EXEC_LOCK_ORDER:FIRST_COMMIT]` (the strict and native gates read it) and the last userspace thread's exit banner (`run-aarch64-test-suite.sh` reads it); and the exec lock-order counters after each exec, which only kernels built with `boot_tests` carry (`#[cfg(feature = "boot_tests")]` in `sys_exec_aarch64`; `run-aarch64-full-test.sh` reads them).

### M5. Bytewise CRC-32C, computed twice per data block

- **Where.**
  - `fs/breenfs/crc32c.rs:29-33` (one table lookup per byte).
  - `ops.rs:2528-2533` (`replace_extent` computes each block's CRC; this is the `Map::fold` in the profile).
  - `commit.rs:364-376` (`prepare` re-checks each data block's CRC, inlined into `prepare_settled_files`).
- **Evidence.**
  - sequential-write's commit worker (kernel thread 3) holds 22,815 of the window's 26,727 samples. `prepare_settled_files` and `Map::fold` are 33.1% and 32.9% of those.
  - The writer is throttled on that worker's progress (E3-9, `vfs.rs:4264-4320`), so the worker sets the row's pace.
- **Closing design.** ARMv8 `CRC32CX` when `ID_AA64ISAR0_EL1.CRC32` is set, and x86's SSE4.2 `crc32` when CPUID reports it, with the table as the fallback. Feature detection at boot picks the routine. Both checks stay, so integrity is not weakened; each becomes about 8 bytes per instruction.
- **As built (F5), deviations from this design (DEV-39(2)):**
  - The fallback is slicing-by-8 (eight 1 KiB tables, one word per step; Kounavis and Berry, IEEE ISCC 2005), not the bytewise table, so a CPU without the instruction gains too. The hardware routine is one dependency chain of `CRC32CX` (or `crc32 r64`) with byte steps for the unaligned head and tail.
  - Both checks stay, as designed. `replace_extent` computes each block's CRC once, over the source; `prepare`'s comparison of each staged block with its REF CRC is a deliberate verify of the bytes publication writes, kept on every path (F5's brief: "if the second is a deliberate verify of what reached the buffer, keep it"). The first round fused the copy with the CRC and dropped that verify on the Files path; review of #3408 held it (a staged block changed after checksumming would reach the disk and fail its next read), and with the instruction the verify costs about 8 bytes per instruction. claim-lint:ok: the host check `a_staged_block_changed_after_checksumming_is_refused_before_any_write` (tools/breenfs-host-tests/src/extent_runs.rs) guards it.
  - The routine is chosen at first use, not by a boot-time call. `crc32c::hardware_available` reads the CPU once and caches the answer. Boot calls it before the root mount and prints the routine (`[boot] BreenFS CRC-32C: ...`). The reason: `crc32c.rs` is compiled into the kernel, three host crates, the EFI stub crate (the stub, the boot manager and the crate's tests) and two `tools/breenfs` test binaries, and a setter only the kernel calls would be dead code in the others. ARM64 builds other than the kernel run at EL0, where `ID_AA64ISAR0_EL1` may trap, so they use the instruction only when their compilation target enables it (`cfg(target_feature = "crc")`, as on Apple Silicon hosts).
  - On x86-64 the instruction is issued by inline assembly, not under `#[target_feature(enable = "sse4.2")]`. That feature would let the compiler use SSE registers in kernel code, which does not save them.
  - Commit-worker wakes (DEV-130(2)). With the instruction, the worker's publications in small-files took 5.2 ms instead of 10.7 ms, so it slept between them, and each create's metadata edit (`edited`) and data write woke it, with nothing due. The woken worker shared the creator's CPU: 120,924 context switches on CPU 0 against 68,638 at main, and create's Reservation phase took 17.1 µs against 6.6 µs (profiles f5-create-head/main-20261130). Those two wakes now happen only for a request the edit raised. The interval, the `background` share, fsync and pressure each already wake the worker where they are raised. claim-lint:ok: tools/breenfs-host-tests/src/worker_wakes.rs small_file_creates_wake_no_commit_worker (64 wakes for 32 creates before, 0 after).
    Admission's wake now uses the worker's own threshold, reaching the share (`>=`) rather than passing it, because without the data write's wake a write that lands exactly on the share would otherwise leave a due pass asleep until the interval (#3408 review). claim-lint:ok: worker_wakes.rs a_write_reaching_the_background_share_wakes_the_commit_worker.

### M6. Eager population of file mappings, and no fault-around

- **Where.** `syscall/mmap.rs:559` calls `file_map::populate(&handle, pgoff, vma.size() / PAGE_SIZE)`, once per page of the VMA. Each file fault maps one page (`memory/file_map.rs` `handle_fault`).
- **Evidence.**
  - driver-mmap: the 64 MiB `mmap` takes 153 µs, about 9 ns for each of its 16,384 pages, which the cache already holds. Linux's row takes 1.0 µs.
  - driver-touch: Breenix takes 16,384 file faults; Linux takes 1,161 over the whole invocation.
  - rustc-vv: Breenix takes 5,754 file faults of 7,537; Linux takes 2,337 faults in total.
- **Closing design.** E3-11: mmap creates the VMA only. A fault fills from the FileCache, reads around a miss, and maps the uptodate neighbours inside the VMA (fault-around). E2.9, which E3-11 needed, merged on 29 Nov.

### M7. ld-breenix walks SysV hash chains, decoding each symbol

- **Where.**
  - `libs/ld-breenix/src/object.rs:363` requires `DT_HASH`.
  - `lookup_symbol` (`:496-519`) walks the bucket chain and calls `symbol()` (`:453-472`) at each step. `symbol()` slices the symbol table and resolves the whole name string before it compares.
  - There is no Bloom filter and no hash compare before the string compare. Each relocation repeats the scope search.
- **Evidence.**
  - rustc-vv: 48 of 52 user samples are in `ld-breenix.so` (`Object::symbol`, `lookup_symbol`, `Image::segments`, `Image::address`), about 12 ms of a 29.8 ms row.
  - hello-object: 57 of 75 user samples.
  - Linux's whole rustc -vV invocation uses 2.4 ms of user CPU.
- **Closing design.** Use `DT_GNU_HASH` when present: Bloom filter first, then the 32-bit hash, then the string. Precompute the name lengths, and keep a per-load resolution cache keyed by symbol name. This is the audit's R30 resolution cache. `bld` must emit `DT_GNU_HASH` (`--hash-style=both`) for the toolchain's objects.

  **F8 implementation notes (DEV-39(2)).** The hosted Rust/Cargo link wrappers and source-built ARM64 `libc.so` emit both hashes because `bld` writes static executables and relocatable files. The ARM64 K5 rustc and driver and K7 Cargo were relinked with both tables from their cached dependency archives and original target spec, since a new bootstrap would rebuild the same compiler and libraries. The loader uses the requested name's length for comparisons, including its terminating NUL, so it can skip a full symbol-name scan without building a second per-object name index. Each resolution cache uses the first object’s preferred hash so a SysV-only scope avoids computing a GNU hash, and relocation checks a compact table of validated PT_LOAD bounds to avoid rereading program headers for each store. [ELF gABI §8](https://gabi.xinuos.com/elf/09-dynamic.html), [GNU Hash ELF Sections](https://blogs.oracle.com/solaris/gnu-hash-elf-sections).

### M8. libc allocator: one process-wide owner word

- **Where.** `libs/libbreenix-libc/src/stdlib/alloc_cache.rs:36-104`: each `take_inner` (`:299-342`) and `put_run` (`:368-393`) takes `OWNER` by compare-exchange and waits on a futex when it is held.
- **Evidence.**
  - malloc-4t: 86% of user samples are in `put_run` and `take_inner`. There are 24,926 futex calls against Linux's 12.
  - Breenix takes 185.5 ms; Linux takes 6.2 ms.
  - malloc-1t pays the same path uncontended: 17.3 ns per pair against 5.4 ns.
- **Closing design.** E7: per-thread caches in front of single-class spans, with O(1) free lists and a central heap used only to refill and drain them.

  **F9 implementation notes (DEV-39(2)).** A span keeps its existing fixed-size slots, and realloc returns the caller's cached slots before attempting in-place growth into adjacent slots. Explicit cache release drains the caller's cache and the central heap because other live threads still own their cached slots. A fork through libc holds the central heap across the syscall so the child can return other threads' idle cache entries; a direct fork has only the child hook, so it leaves their bounded reservations in the child's heap to avoid releasing slots from a partially copied transfer.

### M9. BreenFS metadata operations: copies, re-decoding, and waits on the commit worker

- **Where.**
  - Mutations take `mutation_admission_lock` (`vfs.rs:3835-3845`) and `reserve_with_pressure`. `remove` is `vfs.rs:7033-7075`. The dirty-admission loop parks on `pool.progress.wait` (`vfs.rs:4264-4320`).
  - Decoded nodes are cached under a heap budget (`node_cache.rs:20-23`). The audit's R24 found that a commit discards cached metadata and that the inode cache has 32 slots.
- **Evidence (small-files window, 3.25 s):**
  - `unlinkat`: 10,101 calls at a mean of 175 µs (Linux: about 2.6 µs per unlink).
  - `openat`: 10,149 calls at 82.9 µs (Linux: about 3.9 µs per create, write and close).
  - `newfstatat`: 10,012 calls at 44.2 µs (Linux: about 0.5 µs per stat).
  - `unlinkat`'s own samples are 41% `schedule_from_kernel`, 9% `context_inputs`, 7% `rearm_timer` and 5.5% `pay_owed_wakes`: it parks and switches repeatedly. The window has 245,679 context switches.
  - The rest of `unlinkat`, and most of `openat` and `newfstatat`, is M1 copies (19%, 47%, 56%) and B-tree search.
  - The commit worker uses 1.12 CPU-s beside them.
- **Thin evidence.** Why `unlinkat` parks is not measured: dirty admission, the mount exclusion, or the block cache. Measurement **T1** in section 7 settles it.
- **Closing design.** Two parts:
  - Metadata stays decoded across commits, keyed by (physical block, generation), with inode and positive and negative dentry caches sized to RAM (audit R24, E5's dentry cache).
  - A foreground metadata operation does not wait on the commit worker's progress for metadata room. Releases and refcount changes are delayed references, and free space lives in memory (audit R13). The mount lock is not held across device waits (E5).

### M10. fsync commits a whole generation

- **Where.** fsync publishes a generation: the freeze, the dirty files, the space fixpoint, the COW paths and two flushes (`fs/breenfs/vfs.rs`, `commit.rs:294-396`; audit R20).
- **Evidence.**
  - disk.fsync: 4.8 ms per fsync of a 4 KiB append, against 0.54 ms.
  - The case's 41 fsyncs make 670 block writes (9.5 MiB) and 76 flushes.
  - The commit worker's samples are `memcpy` (24%), `Node::encode` (15%), `read_verified_node` (13%) and `VirtioMmioDevice::probe` (7%, M11).
- **Closing design.** E11's per-inode fsync log, one flush, discarded at the next full commit. It changes the on-disk format, so it needs the operator's Q3 decision. Until then, M1, M5 and M11 lower the cost of each commit.

### M11. virtio-blk re-probes the device to notify a queue

- **Where.** `drivers/virtio/block_mmio.rs:1206-1208` calls `VirtioMmioDevice::probe(state.base)` for each published batch of requests, and `probe` (`mmio.rs:136`) reads the magic, version and device-ID registers before `notify_queue`. Each MMIO read is a trapped access in a VM and a bus round trip on hardware.
- **Evidence.** `probe` takes 6.5% to 7% of the commit worker's samples in fsync and small-files.
- **Closing design.** Keep the probed device handle in the device state, and notify with one register write.

### M12. TCP receive returns one segment per call

- **Where.** `socket/tcp.rs:137-197` returns whatever is queued when the call runs, and the reader is woken once per arriving segment.
- **Evidence.** For 32 MB, Breenix makes 20,334 `recv_from` calls (1.57 KB each) and Linux makes 501 (64 KB each). Interrupt handlers take 0.066 of Breenix's 0.114 busy CPU-s.
- **Thin evidence.** Whether delivery is per segment because of the receive interrupt rate or because of the wake rule is not measured (**T5**).
- **Closing design.** Batched receive completion (a NAPI-style budget and the device's interrupt suppression), so a woken reader finds several segments, as in E10's RX pass.

### Smaller findings

- **The libc rwlock asks the kernel for its policy on each blocking write lock.** `pthread.rs:2353-2356` calls `scheduling()` (`:2296-2300`, `SCHED_GETSCHEDULER`). cargo-noop makes 1,625 such calls; Linux makes 0.
- **cargo-noop makes 3,164 futex calls against Linux's 35.** Their mean is 0.21 µs, so they do not block. Which lock issues them is not attributed.

## 5. Each row over 2×

Times are per row as bbench times them. Breenix figures are the profile and its kernel accounting; Linux figures are `perf stat` and `strace -c -f` over the whole invocation. "B" is Breenix and "L" is Linux.

### memory.driver-mmap, 174×

- **Breenix.** 173.8 µs per map. In the profile, the 64 MiB `mmap` is the longest of 13 calls at 153 µs, and the touch that follows takes 16,384 file faults.
- **Linux.** 1.0 µs per map. The whole invocation has 18 `mmap` calls and 1,163 page faults.
- **Mechanism.** M6: `syscall/mmap.rs:559` populates one entry for each of the VMA's 16,384 pages, which the cache already holds.
- **Design.** Lazy mmap, which creates the VMA only.
- **Path.** F2 174× → 165×; F6 165× → 2.38×; F3 2.38× → 2.14× (predicted after the list: 2.14×). The remainder is the cost of the syscall itself (M3).

### memory.driver-touch, 2.88×, and memory.driver-map-touch, 2.98×

- **Breenix.** 4.84 ms and 5.00 ms. There are 16,384 file faults from the cache, 0.09 µs each inside the handler (1.48 ms). The rest of the row is exception entry and return: M3's 1 KiB `memset` on each return, plus the masked return path.
- **Linux.** 1.68 ms. There are 1,161 faults for the whole invocation (fault-around), and 3.0 ms of system time.
- **Mechanism.** M6 (one page per fault) and M3 (the cost of each return).
- **Path.** F2 2.88× → 1.90×; F6 1.90× → 1.05×; F3 1.05× → 1.00× (predicted after the list: 1.00×).

### disk.unlink, 83.7×; disk.stat, 74.1×; disk.create, 21.9×

These three rows share the small-files case: 10,000 files are created, then stat-ed, then unlinked.

| | Breenix | Linux |
|---|---|---|
| create (openat + write + close) | 0.909 s: `openat` 10,149 × 82.9 µs, `write` 10,010 × 8.6 µs | 0.0416 s |
| stat | 0.381 s: `newfstatat` 10,012 × 44.2 µs | 0.0051 s |
| unlink | 2.25 s: `unlinkat` 10,101 × 175 µs | 0.0269 s |
| CPU split | 2.93 CPU-s in syscalls, 1.12 CPU-s in the commit worker, 68.5% idle over 4 CPUs | 69 ms of system time, 6 ms of user time for the whole invocation |
| Syscall counts | Same as Linux, about 10,000 of each | `openat` 10,131, `statx` 10,019, `unlinkat` 10,101 |

- **Mechanisms.**
  - M9: `unlinkat` parks and switches (41% of its samples are `schedule_from_kernel`), and the window has 245,679 context switches.
  - M1: node copies are 19% of `unlinkat`, 47% of `openat` and 56% of `newfstatat`.
  - M9 again: metadata is re-decoded after each commit.
  - M5 and M11 add to the commit worker.
- **Regression.** unlink read 45× to 66× on the evening of 28 Nov, and 72× to 95× since 6:03 PM ET on 29 Nov. Section 3 names the three PRs to test.
- **Paths.**
  - unlink: F2 83.7× → 67.8×; F10 66.4× → 53.1×; F11 53.1× → 7.97× (predicted after the list: 7.89×)
  - stat: F2 74.1× → 37.8×; F10 37.8× → 5.67× (predicted after the list: 5.67×)
  - create: F2 21.9× → 13.1×; F10 12.7× → 7.64×; F11 7.64× → 4.58× (predicted after the list: 4.54×)
- **Remaining gap.** After the list, it is the cost of each B-tree edit, and is best judged after T1 and T2.

### memory.malloc-4t, 30.1×, and memory.malloc-1t, 3.20×

- **Breenix.** 185.5 ms and 17.3 ms for 1M allocate-and-free pairs per thread. In malloc-4t, 0.58 of 0.69 busy CPU-s is user time, 86% of it in `alloc_cache::put_run` and `take_inner`. There are 24,926 futex calls (0.073 CPU-s).
- **Linux.** 6.2 ms and 5.4 ms. There are 12 futex calls, and 31.0 ms of user CPU across the four threads.
- **Mechanism.** M8, one process-wide owner word. This row runs the current static libc, so M2 does not apply to it.
- **Paths.**
  - malloc-4t: F9 29.5× → 1.98× (predicted after the list: 1.92×)
  - malloc-1t: F9 3.20× → 1.50× (predicted after the list: 1.50×)

### disk.sequential-write, 14.5×, and disk.sequential-read, 7.81×

- **Breenix, write.** 6.15 s to write and fsync 1 GiB.
  - The commit worker (kernel thread 3) uses 5.57 of 6.63 busy CPU-s. Of that, 66% is bytewise CRC-32C (M5), 15% is `memcpy` and 4.7% is `memset` (M1).
  - There are 16,637 block writes. Device write waits total 61 ms.
- **Breenix, read.** 0.334 s to read the 1 GiB back. 87% of `read`'s samples are `memcpy` (M1), cache to staging, and the staging copy to user is word by word (`syscall/userptr.rs:150-175`).
- **Linux.** 0.4255 s to write and 0.0428 s to read. Its `write` calls are 1,026 at 160 µs and its `read` calls 1,124 at 41 µs (strace). System CPU is 251 ms.
- **Mechanisms.** Write: M5 and M1. Read: M1, plus the double copy (E3-15).
- **Paths.**
  - write: F2 14.5× → 12.4×; F5 12.4× → 4.85×; F15 4.80× → 4.56× (predicted after the list: 4.56×)
  - read: F2 7.81× → 2.03×; F15 2.03× → 1.32× (predicted after the list: 1.32×)

### compile.yes-dev-box, 11.9×, and compile.yes-release, 7.04×

| | yes-dev-box (B / L) | yes-release (B / L) |
|---|---|---|
| Row | 1.467 s / 0.123 s | 7.327 s / 1.041 s |
| Busy CPU | 3.79 CPU-s / 0.199 CPU-s | 20.16 CPU-s / 1.53 CPU-s |
| getpid | 1,635,630 calls, 2.41 CPU-s / 18 calls | 6,710,079, 8.25 CPU-s / 20 |
| mmap / munmap | 13,526 / 12,446, 0.35 CPU-s / 591 / 281 | 89,310 / 88,218, 6.75 CPU-s / 581 / 283 |
| mprotect | 1,515 / 256 | 13,602 / 227 |
| Page faults | 134,079 (62,386 zero-fill at 3.5 µs) / 54,233 | 242,904 (169,459 zero-fill at 38.7 µs) / 95,696 |
| User | 0.35 CPU-s (libc `alloc_cache::take` first) / 0.149 | 2.07 CPU-s (`alloc_cache::take` 0.48 s) / 1.47 |

- **Mechanisms.**
  - M2: the stale `libc.so`, with getpid per malloc and mmap under contention.
  - M1: `memmove` over the VMA `Vec` is 41% to 49% of `mmap` and `munmap`. The VMAs are kept in a sorted `Vec` (`memory/address_space.rs:32`, inserted at `:87` and `syscall/mmap.rs:959-962`, removed at `:1100-1102`), so each insert or remove shifts the tail of the array.
  - M3: the cost of each of those millions of returns.
  - M7: dynamic linking of each rustc.
  - M8: the single-owner allocator, once M2 is fixed.
- **Paths.**
  - yes-dev-box: F2 11.9× → 10.1×; F1 10.1× → 3.83×; F8 3.60× → 3.31×; F9 3.31× → 3.15×; F3 3.15× → 2.99× (predicted after the list: 2.90×)
  - yes-release: F2 7.04× → 5.63×; F1 5.63× → 2.40×; F9 2.28× → 1.83×; F3 1.83× → 1.73× (predicted after the list: 1.73×)

### compile.rustc-vv, 9.49×, and process.rustc-first-output, 9.70×

- **Breenix.** 29.8 ms and 25.5 ms. Within the window:
  - user 13 ms: `ld-breenix.so` symbol lookup is 48 of 52 user samples (M7);
  - 9,440 getpid calls (M2);
  - 7,537 faults, 5,754 of them file faults (M6) and 1,384 copy-on-write;
  - 3 execs at 578 µs (M4);
  - `memcpy` is 20% of the kernel samples (M1).
- **Linux.** 3.1 ms and 2.6 ms. Over the invocation: 2.4 ms of user CPU, 2.1 ms of system CPU, 2,337 faults and 68 `mmap` calls.
- **Paths.**
  - rustc-vv: F2 9.49× → 8.54×; F1 8.54× → 7.11×; F6 7.11× → 6.61×; F4 6.61× → 6.28×; F8 6.28× → 3.77× (predicted after the list: 3.47×)
  - first-output: F2 9.70× → 8.73×; F1 8.73× → 7.02×; F6 7.02× → 6.53×; F4 6.53× → 6.20×; F8 6.20× → 3.72× (predicted after the list: 3.43×)
- **Remaining gap.** About 3.5× after the list: the faults that remain, exec, and the waits in the window that are not attributed.

### disk.fsync, 8.89×

- **Breenix.** 4.8 ms per fsync of a 4 KiB append. Each fsync is a generation commit (M10).
  - The commit worker's samples are `memcpy` 24% (M1), `Node::encode` 15%, `read_verified_node` 13% and `VirtioMmioDevice::probe` 7% (M11).
  - Over the case there are 670 block writes and 76 flushes.
- **Linux.** 0.54 ms. 34 fsync calls at 18 µs of CPU each, and 1.5 ms of system time for the whole invocation.
- **Note.** E3-8b's change added +25.7% (DEV-122).
- **Path.** F2 8.89× → 6.75×; F5 6.75× → 6.21×; F11 6.21× → 5.59×; F13 5.59× → 5.26×; F12 5.26× → 1.58× (predicted after the list: 1.58×)

### process.fork-exec, 8.40×

- **Breenix.** 1.625 ms per child.
  - exec: 101 at a mean of 677 µs, 77% of samples in `log_bytes_at`.
  - exit_group: 0.071 CPU-s, 82% of samples in `serial_line::emit`.
  - clone: 158 µs, with nine serial breadcrumbs each (M4).
- **Linux.** 0.194 ms per child. There are 100 `clone` calls at 32 µs and 102 `execve` calls (strace).
- **Path.** F2 8.40× → 7.98×; F4 7.98× → 2.47×; F7 2.40× → 1.80× (predicted after the list: 1.80×)

### disk.walk, 7.54×

- **Breenix.** 9.3 ms. 428 `getdents64` calls at 18.1 µs, 23% of their samples in `memcpy` (M1), and the rest in `readdir`, `NodeFetcher::get` and kmem.
- **Linux.** 1.24 ms, with 426 `getdents64` calls.
- **Mechanisms.** M1, and M9's re-decoding of directory leaves.
- **Path.** F2 7.54× → 6.03×; F10 6.03× → 3.02× (predicted after the list: 3.02×)

### compile.cargo-noop, 7.55×

- **Breenix.** 43.4 ms. Breenix's count, then Linux's:
  - getpid: 36,425 against 14 (20 ms of CPU; M2).
  - `newfstatat`: 279 calls at 23.8 µs, against 268 `statx` and 16 `newfstatat` at about 2 µs (M1 is 55% of these, then M9).
  - `sched_getscheduler`: 1,625 against 0 (the rwlock).
  - futex: 3,164 against 35.
  - exec: 3 at 947 µs (M4).
- **Linux.** 5.75 ms.
- **Path.** F2 7.55× → 5.89×; F1 5.89× → 3.12×; F4 3.06× → 2.87×; F10 2.87× → 2.64×; F3 2.64× → 2.51× (predicted after the list: 2.36×)

### compile.hello-object, 5.77×

- **Breenix.** 51.5 ms.
  - 22,892 getpid calls (M2).
  - User time 20 ms, 57 of 75 samples in `ld-breenix` (M7).
  - 15,206 faults: 3,107 zero-fill, 10,715 file and 1,384 copy-on-write. 46% of the fault samples are `memset` (M1), and the file faults are M6.
  - 994 futex calls.
- **Linux.** 8.9 ms, with 5,813 faults and 507 futex calls.
- **Path.** F2 5.77× → 5.02×; F1 5.02× → 3.83×; F6 3.83× → 3.56×; F4 3.56× → 3.42×; F8 3.42× → 2.39×; F9 2.39× → 2.27× (predicted after the list: 2.16×)

### process.getpid, 5.15×

- **Breenix.** 542.5 ms for 1M calls, against 105.3 ms. The handler is 9 ns. 2,066 of 2,494 samples are the masked entry and return path (M3, including M1's 1 KiB `memset`).
- **Path.** F2 5.15× → 3.91×; F3 3.91× → 2.15× (predicted after the list: 2.15×)

### memory.anonymous-touch, 2.42×

- **Breenix.** 83.8 ms. 65,575 zero-fill faults at a mean of 1.18 µs in the handler: `memset` is 48% of their samples (M1), `anon_map::handle_fault` 29% and `Regime::enter` 9%.
- **Linux.** 34.7 ms. 65,672 faults and 34.4 ms of system time, so about 0.52 µs per fault.
- **Path.** F2 2.42× → 1.31×; F3 1.31× → 1.20× (predicted after the list: 1.20×)

### network.tcp-host-to-guest, 2.05×

- **Breenix.** 487 MB/s. 20,334 `recv_from` calls at 2.5 µs (48% `TcpSock::recv_user`, 19% `memcpy`). Interrupts take 0.066 CPU-s.
- **Linux.** 1,001 MB/s with 501 `recvfrom` calls.
- **Mechanisms.** M12 and M1.
- **Path.** F2 2.05× → 1.85×; F3 1.85× → 1.76×; F14 1.76× → 1.14× (predicted after the list: 1.14×)

### network.scp-upload, 2.00× (no Breenix profile)

- **Linux.** 82 ms. The guest `sftp-server` makes 500 reads and 512 `ppoll` calls.
- **Breenix.** 163 ms, but the row was not profiled.
- **Prediction.** It rests on M1 and M12 only: F2 2.00× → 1.90×; F14 1.90× → 1.62× (predicted after the list: 1.62×).


## 6. Ranked fix list

The model (`out/gapplan/model.py`) gives each fix a predicted factor for each row it moves. Each factor comes from the profile shares in sections 4 and 5. It ranks the fixes greedily, by the drop in log geometric mean over the 31 rows per hour of work, each step evaluated after the fixes above it. No prediction goes below parity. "Hours" covers the change, its check-first host tests, one acceptance boot and the ARM64 before/after pair.

| Rank | Fix | Rows it moves, with predicted ratio (before → after) | Size | Risk | Depends on | Planned as | Geomean after | Drop per hour |
|---:|---|---|---|---|---|---|---:|---:|
| 1 | **F2** Word/pair kernel memcpy, memmove and memset (DC ZVA zeroing) | getpid 5.15× → 3.91×; anonymous-touch 2.42× → 1.31×; driver-touch 2.88× → 1.90×; driver-map-touch 2.98× → 1.94×; sequential-read 7.81× → 2.03×; sequential-write 14.5× → 12.4×; create 21.9× → 13.1×; stat 74.1× → 37.8×; unlink 83.7× → 67.8×; walk 7.54× → 6.03×; fsync 8.89× → 6.75×; tcp-host-to-guest 2.05× → 1.85×; scp-upload 2.00× → 1.90×; scp-download 1.84× → 1.75×; tcp-guest-to-host 1.22× → 1.16×; yes-release 7.04× → 5.63×; yes-dev-box 11.9× → 10.1×; cargo-noop 7.55× → 5.89×; hello-object 5.77× → 5.02×; rustc-vv 9.49× → 8.54×; rustc-first-output 9.70× → 8.73×; fork-exec 8.40× → 7.98×; driver-mmap 174× → 165× | 1 PR, 8 h | medium | - | New (no plan covers the kernel's own mem* routines) | 4.24 | 2.62% |
| 2 | **F1** Ship the current libc as the toolchain's shared libc.so | yes-release 5.63× → 2.40×; yes-dev-box 10.1× → 3.83×; cargo-noop 5.89× → 3.12×; hello-object 5.02× → 3.83×; rustc-vv 8.54× → 7.11×; rustc-first-output 8.73× → 7.02× | 1 PR, 6 h | medium-low (the pinned K5 libc.so ABI must stay a superset) | - | New (R9 interim reached libc.a and static programs on 27 Nov, but not the staged libc.so) | 3.83 | 1.69% |
| 3 | **F6** E3-11 lazy mmap with fault-around | driver-mmap 165× → 2.38×; driver-touch 1.90× → 1.05×; driver-map-touch 1.94× → 1.06×; rustc-vv 7.11× → 6.61×; rustc-first-output 7.02× → 6.53×; hello-object 3.83× → 3.56× | 1 PR, 12 h | medium-high (fault path) | E2.9 (merged) | E3-11 (held by DEV-121; E2.9 merged Nov 29) | 3.19 | 1.54% |
| 4 | **F4** No synchronous console or serial records on fork, exec and exit | fork-exec 7.98× → 2.47×; cargo-noop 3.06× → 2.87×; rustc-vv 6.61× → 6.28×; rustc-first-output 6.53× → 6.20×; hello-object 3.56× → 3.42× | 1 PR, 4 h | low | - | New (audit local finding on sys_brk is the same class) | 3.05 | 1.14% |
| 5 | **F5** Hardware CRC-32C by feature detection | sequential-write 12.4× → 4.85×; fsync 6.75× → 6.21× | 1 PR, 5 h | low | - | Audit Phase 1.8 (hardware CRC-32C), not yet scheduled | 2.94 | 0.69% |
| 6 | **F8** ld-breenix: GNU hash, hash-first compare, resolution cache | rustc-vv 6.28× → 3.77×; rustc-first-output 6.20× → 3.72×; hello-object 3.42× → 2.39×; yes-dev-box 3.60× → 3.31× | 2 PR, 8 h | low-medium | Hosted dynamic links emit DT_GNU_HASH | Audit R30 / E12 (growable loader registry with a resolution cache) | 2.80 | 0.60% |
| 7 | **F9** E7 libc allocator: per-thread caches | malloc-4t 29.5× → 1.98×; malloc-1t 3.20× → 1.50×; yes-release 2.28× → 1.83×; yes-dev-box 3.31× → 3.15×; hello-object 2.39× → 2.27× | 3 PR, 24 h | medium | F1 (to reach the toolchain) | E7 (production libc allocator) | 2.48 | 0.51% |
| 8 | **F10** BreenFS metadata kept across commits; inode and dentry caches sized to RAM | stat 37.8× → 5.67×; create 12.7× → 7.64×; unlink 66.4× → 53.1×; walk 6.03× → 3.02×; cargo-noop 2.87× → 2.64× | 3 PR, 24 h | medium | measurement T2 | Audit 1.7 / R24, E5 (dentry cache) | 2.22 | 0.46% |
| 9 | **F3** Lean syscall and exception return (one pending-work word) | getpid 3.91× → 2.15×; driver-touch 1.05× → 1.00×; driver-map-touch 1.06× → 1.00×; anonymous-touch 1.31× → 1.20×; tcp-host-to-guest 1.85× → 1.76×; yes-release 1.83× → 1.73×; yes-dev-box 3.15× → 2.99×; cargo-noop 2.64× → 2.51×; driver-mmap 2.38× → 2.14× | 2 PR, 12 h | medium (Tier-2 context_switch.rs) | F2 (order only) | E9.3 (deferred work and the nesting word), widened to the return path | 2.13 | 0.34% |
| 10 | **F11** BreenFS foreground metadata ops stop waiting on the commit worker | unlink 53.1× → 7.97×; create 7.64× → 4.58×; fsync 6.21× → 5.59× | 3 PR, 30 h | high | measurement T1 | E5 (BreenFS concurrency) with audit R13 (delayed refs, in-memory free space) | 1.97 | 0.27% |
| 11 | **F14** virtio-net receive: larger rings and batched delivery | tcp-host-to-guest 1.76× → 1.14×; scp-upload 1.90× → 1.62×; scp-download 1.75× → 1.57× | 2 PR, 10 h | medium | - | E10 PR 6 (RX pass, held by DEV-121) / R22 | 1.92 | 0.23% |
| 12 | **F13** virtio-blk notify without re-probing the device | fsync 5.59× → 5.26× | 1 PR, 1.5 h | low | - | New | 1.92 | 0.20% |
| 13 | **F15** E3-15 direct copies between user memory and cache frames | sequential-read 2.03× → 1.32×; sequential-write 4.80× → 4.56× | 1 PR, 8 h | medium | F2 | E3-15 | 1.89 | 0.19% |
| 14 | **F7** E3-12 lazy exec (text shared from the cache) | fork-exec 2.40× → 1.80× | 1 PR, 8 h | medium | F6 | E3-12 (held by DEV-121) | 1.86 | 0.17% |
| 15 | **F12** E11 fsync log tree (on-disk format v2) | fsync 5.26× → 1.58× | 4 PR, 40 h | high (format change, operator Q3) | operator decision Q3, F11 | E11 / R20 | 1.79 | 0.10% |
| 16 | **F16** libc rwlock: no sched_getscheduler per write lock | below 4% on each row | 1 PR, 1.5 h | low | F1 (to reach the toolchain) | New | 1.79 | 0.09% |

Predicted ratio of each of the 31 rows after the whole list:

| Row | Now | After the list | Fixes that move it |
|---|---:|---:|---|
| `memory.driver-mmap` | 174× | 2.14× | F2, F6, F3 |
| `disk.unlink` | 83.7× | 7.89× | F2, F10, F11 |
| `disk.stat` | 74.1× | 5.67× | F2, F10 |
| `memory.malloc-4t` | 30.1× | 1.92× | F9 |
| `disk.create` | 21.9× | 4.54× | F2, F10, F11 |
| `disk.sequential-write` | 14.5× | 4.56× | F2, F5, F15 |
| `compile.yes-dev-box` | 11.9× | 2.90× | F2, F1, F8, F9, F3 |
| `process.rustc-first-output` | 9.70× | 3.43× | F2, F1, F6, F4, F8 |
| `compile.rustc-vv` | 9.49× | 3.47× | F2, F1, F6, F4, F8 |
| `disk.fsync` | 8.89× | 1.58× | F2, F5, F11, F13, F12 |
| `process.fork-exec` | 8.40× | 1.80× | F2, F4, F7 |
| `disk.sequential-read` | 7.81× | 1.32× | F2, F15 |
| `compile.cargo-noop` | 7.55× | 2.36× | F2, F1, F4, F10, F3 |
| `disk.walk` | 7.54× | 3.02× | F2, F10 |
| `compile.yes-release` | 7.04× | 1.73× | F2, F1, F9, F3 |
| `compile.hello-object` | 5.77× | 2.16× | F2, F1, F6, F4, F8, F9 |
| `process.getpid` | 5.15× | 2.15× | F2, F3 |
| `memory.malloc-1t` | 3.20× | 1.50× | F9 |
| `memory.driver-map-touch` | 2.98× | 1.00× | F2, F6, F3 |
| `memory.driver-touch` | 2.88× | 1.00× | F2, F6, F3 |
| `memory.anonymous-touch` | 2.42× | 1.20× | F2, F3 |
| `network.tcp-host-to-guest` | 2.05× | 1.14× | F2, F3, F14 |
| `network.scp-upload` | 2.00× | 1.62× | F2, F14 |
| `network.scp-download` | 1.84× | 1.57× | F2, F14 |
| `network.tcp-guest-to-host` | 1.22× | 1.16× | F2 |
| `ssh.hmac-sha256-o3` | 1.05× | 1.05× | - |
| `memory.copy-bytes` | 1.02× | 1.02× | - |
| `ssh.hmac-sha256-oz` | 1.00× | 1.00× | - |
| `ssh.aes256-gcm-o3` | 1.00× | 1.00× | - |
| `ssh.aes256-gcm-oz` | 0.99× | 0.99× | - |
| `ssh.round-trip` | 0.37× | 0.37× | - |

Why the order is what it is:

- F2 and F1 are independent and cheap, and between them they move 23 of the 31 rows by more than 4%. Both can start at once in separate lanes.
- F6 is E3-11, already designed, and the only fix for driver-mmap.
- F4 and F5 are small, and each removes most of one row's gap.
- The BreenFS foundation items (F10, F11, F12) move the largest single ratios. They rank lower only because they are large, and F11 should not start until T1 has said what `unlinkat` waits on.

### F10 scope after DEV-133 and DEV-134

T1/T2 measured about 21 `getattr` and 10 `lookup_open` operations per path syscall at `f8100bfc5`, with a 99.8% decoded-node hit rate. F10 now caches positive pathname bindings and stat attributes before BreenFS transaction traversal. The predicted factors against the paired before half are 0.15 for `disk.stat`, 0.50 each for `disk.create` and `disk.unlink`, and 0.90–0.95 for Cargo no-op and the measured compile rows. The earlier `disk.walk` prediction depended on the decoded-metadata work. The timed directory enumeration still uses `readdir`.

The remaining F11 measurement was one warm `small-files` profile at `35dc0836a`, `f10-lock-split-20261130`. The create bracket contained 10,105 creates, 10,009 writes and 33 publication completions. Over 411,696 `foreground_lock` acquisitions, lock wait totaled 172.96 ms (0.420 µs per acquisition, 17.12 µs per create) and materialization totaled 58.90 ms (0.143 µs per acquisition, 5.83 µs per create). Lock wait took 74.6% of the split. The original combined span also includes other producers and the extra profile accounting, so its total is larger. Host load was 5.11 at launch and these are elapsed spans. F10 avoids lock acquisitions on cache hits and leaves the locking and replay of remaining passes to BreenFS.

The VFS stores names and inode attributes in separate bounded tables so a mode, ownership, timestamp, size or link-count edit invalidates the attribute slot shared by an inode's hard links. Directory entries retain an incarnation during a walk. File entries use weak handles, leaving orphan reclamation tied to live opens and mappings. Read-only observers and staging roots use the existing walk because they must observe external publication or serialize opens with staging detach. The stat syscall reads cached attributes through the BreenFS adapter before transaction traversal.

The lock order is BreenFS mount exclusion before a cache slot. Hits only copy attrs or clone a handle. Misses release the slot before backend work and publish only at the same revision. Mount traversal continues to check the live registry, and mount-table changes advance the cache topology revision. The cache uses positive entries only.

## 7. Thin evidence, and the measurement that settles each point

Each measurement is one targeted run with its prediction written first, per the code-first rule. Each is a counter read or a stamp, not a timed series.

| ID | Question | Measurement | Prediction |
|---|---|---|---|
| T1 | What does `unlinkat` wait on in small-files (M9, F11)? | Read `/proc/breenix/fs-mutation-costs` before and after one small-files run (it reports Wait, MountExclusion, Reservation, Edit and Publication per operation) | Unlink's Wait phase (dirty admission behind the commit worker) is most of its 175 µs |
| T2 | How much of each stat and create is node re-decoding (F10)? | A node-cache hit/miss/decode counter, read over the stat phase | Several decodes per `newfstatat`, most of them misses after the previous commit |
| T3 | How long does the return path take, part by part (M3, F3)? | CNTVCT stamps at five points of the getpid path under the `profile` feature, averaged over 1M calls | The 1 KiB `memset` is 100 to 200 ns, and the rest of the per-return work about 150 ns |
| T4 | What do the rewritten mem\* routines sustain (F2)? | A boot-time kernel self-measurement of a 1 MiB copy and a 4 KiB zeroing, before and after | About 3.5 GB/s now, and above 15 GB/s after |
| T5 | Why does TCP receive deliver one segment per call (M12, F14)? | Count receive interrupts and wakes per `recv_from` in the tcp-recv case | About one receive interrupt and one wake per segment |
| T6 | How much does F1 move the compile rows? | It needs no separate measurement: F1's own before/after pair settles it. The prediction is the riskiest in the plan, because the remaining single-owner contention among LLVM threads (M8) is unmeasured on the toolchain. | yes-release 2.4×, yes-dev-box 3.8× (after F2) |

Smaller unknowns:

- **scp-upload** has no Breenix profile. Its 2.0× is predicted from M1 and M12 only.
- **The 66% to 75% idle** in the rustc and cargo windows is partly the bbench harness waiting on its child. Within the child, waits that are not syscalls are not attributed.
- **Lazy exec (F7).** exec's cost once M4's records are gone is not measured; F4's after-profile settles it.

## 8. Items the profile shows will not move any row

These were held by DEV-121. Each was checked against the 16 ranked fixes, and 0 of the 16 depend on it.

- **E1-14, the E1-18 follow-ups and E1-21** (out-of-memory handling). No row's samples reach an allocation-failure path. In the receipts of 15 of the 16 profiled cases, MemFree is at least 1,437,768 kB of 1,998,268 kB. The exception is the sequential case, at 385,680 kB while the 1 GiB file is cached, and its samples show no reclaim path.
- **E2.10b-f and E2.11** (syscall classes; x86 interrupts on). The ARM64 rows show the class and custody work only as a few percent of getpid's samples (`KillCustody::enter_syscall_as`, 1.7% of yes-release's getpid context). F3 is the item that moves those rows.
- **E3-8b (#3396).** Its write-protect-during-freeze mechanism runs when a mapped page is stored to during a freeze. No profiled row shows that path, and its matched pair was confounded (DEV-122(1)). Answering DEV-122(2): **it waits.** One caution: F1, F2, F5 and F13 each change the cost of a commit. E3-8b's fsync +25.7% should be judged after they land, not against today's numbers.
- **E3-13 and E3-14** (mapped-page reclaim, OOM policy). No row runs under memory pressure.
- **E4.4 to E4.6** (async queue, AHCI NCQ, NVMe). The rig is virtio-blk. The disk rows are bound by CPU (M1, M5, M9), not by device queueing: in the sequential window, block writes wait 61 ms in total.
- **E6 (x86 hard-float).** There is no ARM64 row for it, and the crypto rows are already at 0.99× to 1.05×.
- **E9.4 to E9.7** (thread registry, CPU identity, tickless idle, x86 PCIDs). No row's samples are in these paths.
- **E10 beyond the receive path.** tcp-guest-to-host is at 1.22× and ssh.round-trip at 0.37×.
- **E12 large pages.** Linux took 65,672 faults for anonymous-touch, so it used 4 KiB pages too. Parity there comes from the cost of each fault (F2, F3), not from superpages.
- **#3380** (a host test's frame-allocator baseline) and **the DEV-114(2) noise item**. The noise item becomes useful only for checking moves of 5% to 20%. The ranked fixes predict moves of 25% or more on their own rows.

## 9. Order of work this plan proposes to the coordinator

1. Two lanes start now: F2 (kernel) and F1 (toolchain staging). Both are small and independent, and both predict a large drop in the geometric mean. Then F4 and F5 on the same lanes.
2. F6 (E3-11), then F7 (E3-12), on the kernel lane after F2.
3. T1 and T2, each a single targeted run, before F10 and F11 are designed further.
4. F8 (ld-breenix) and F9 (E7) on the userland lane after F1.
5. F3 after T3. F13 and F16 alongside whatever touches their files.
6. F12 (E11) waits for the operator's format decision (audit Q3).

Each item names its rows and their predicted ratios from section 6. Each gets its ARM64 before/after pair. An item that misses its prediction is re-attributed before the next item starts (DEV-121(4)).

## DEV-144(3): Host test repairs

- The BreenFS replay fixture invalidates the pathname attribute slot before the clean backend lookup and after the synthetic touch because `8719c40ec` lets a valid slot answer without entering the replay path.
- The GT710 output perturbation fixture doubles both dimensions of its EDID timing because `f0385e26f` requires an exact 2:1 scale-2 viewport relative to that raster.
- The E1-12 set-ID ordering check follows `populate_for_mmap` because E3-11 (`22f92eea6`) moved eager population under that helper while keeping any population refusal before the inode update.
- The allocation inventory follows the moved descriptor and boot-probe sites and records the added packet, profiler and boot-measurement sites because their reservations or test-only build scopes already govern those calls.
- Packet-pool publication keeps spare capacity in the bounded slot array because boxing a partially filled array can reallocate after DMA backing has been provisioned.
- The SMB daemon host fixture uses a thread-local descriptor and the cached allocation APIs because `238ccd93c` moved normal allocation and cache draining onto that path.

## Appendix: artifacts

- Breenix profile: `/Users/wrb/Library/Caches/fastr-rollout/2026-11-30/speed-attribution-0830/out/breenix/`
- Linux profile: `/Users/wrb/Library/Caches/fastr-rollout/2026-11-30/speed-attribution-0830/out/linux/`
- This plan's analysis: `/Users/wrb/Library/Caches/fastr-rollout/2026-11-30/speed-attribution-0830/out/gapplan/`:
  - the cross-tabs (`xtab-*.txt`, `memshare.txt`);
  - the history (`history.txt`, `history.json`);
  - the model (`model.py`, `model.json`, `model.txt`);
  - the shipped `libc.so` disassembly (`libc-so-k5.disasm.txt`).
