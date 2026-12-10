# ARM64 regression run, 2026-12-10 (DEV-338(3), triage DEV-124)

The ARM64 performance program stopped at the waypoint of DEV-337 (main d977ae6ba). This
run checks that no earlier phase broke a suite. The last full ARM64 run, on 1 December at
65d531d4a, passed 18 of 19 suites and 3,033 of 3,034 cases.

Process (DEV-339): one full run, then only the suites a fix reaches, once each.

## First run: the 19 suites in one boot

Head c652873b0: main d977ae6ba with the boot-stack test from dbe305abf cherry-picked (no
change to the image). `scripts/boot-interactive.sh --mode suite --suite all --gpu-gl`,
one headed ARM64 QEMU boot under the bench-sitting lock, started at a one-minute load of
8.65. All 19 suites ran in that boot. Scored with `scripts/suite-sequence.py score`:
17 of 19 suites, 3,033 of 3,035 cases. The memory reclaimed reading passed for each suite.

| Suite | Passed | Failed |
|---|---|---|
| console | 89 | 0 |
| directories | 117 | 0 |
| processes | 154 | 0 |
| signals | 126 | 0 |
| time | 92 | 0 |
| memory | 120 | 0 |
| threads | 143 | 0 |
| ipc | 140 | 0 |
| terminals | 152 | 0 |
| networking | 194 | 0 |
| libc | 260 | 0 |
| rust-std | 174 | 0 |
| utilities | 194 | 0 |
| sdk | 108 | 0 |
| gpu | 170 | 0 |
| breengel | 400 | 1 (windows/churn) |
| ui-testing | 108 | 0 |
| gui-apps | 74 | 0 |
| files-io | 218 | 1 (fcntl/lock-efault) |

## Failures

### files-io fcntl/lock-efault: R, defect in the case

Serial: `F_SETLK with an unmapped struct flock: expected EFAULT (14), got EINVAL`, after
F_GETLK on the same address had answered EFAULT.

- Both commands share `fcntl_record_lock` (kernel/src/syscall/handlers.rs) up to the copy of
  the struct; past the copy, EINVAL comes only from the struct's contents (type, whence,
  range). So the second call read a mapped page.
- Between the two calls the case ran `expect_errno`, which allocates. libc's malloc takes
  its arenas from mmap, and mmap places a mapping at the top of the highest free gap that
  fits (`MmapGaps::highest_fit`, kernel/src/syscall/memory_common.rs). The page the case
  had just unmapped is the top of that gap, so the next mapping of any length ends on it.
  POSIX munmap frees the addresses for reuse, so the kernel answered correctly; the
  case's premise (the page stays unmapped across an allocation) did not hold.
- Classed R with the defect in the case: the commit that moved an allocation between the
  two calls onto that page is not isolated, and the brief says R when in doubt.

Fix, 26cb25b0b: both calls run before anything that can allocate, and both answers are
checked after. The assertions are unchanged. `tests/files_io_lock_efault_test.py`
compiles the production case against a stand-in kernel with top-down placement: red on
the case at d977ae6ba (1 passed, 1 failed: F_SETLK got errno 22), 2 of 2 here, and a
kernel whose F_SETLK answers EINVAL for an unmapped page still fails the case.

### breengel windows/churn: R, defect in the case's rule

Run 1: `MemFree changed by -8 kB; frames gained: 1 at memory/kmem.rs:302, 1 at
memory/process_memory.rs:2332; sites above their fewe...`, cut at the serial line's
160-byte limit (`MSG_MAX`, libs/libbreenix/src/suite.rs) before the rule that failed.

1. Diagnostic, da7e96932: the failure line now leads with the failed rules (each held
   site with its frames at the warm-up, baseline, midpoint and end, and its frames mapped
   into a user page table). No rule changed. Its host test is red on the old case.
2. Prediction, written before boot 2: if churn fails the same way, its line reads
   `held process_memory.rs:2332 W/B/M/E map E'`, and E' equal to E means a live process maps
   the frame (a copy-on-write copy it took), not a leak. In run 1 that site's `mapped=`
   count equalled its frames in 19 of 19 per-suite frame dumps.
3. Boot 2 (breengel and files-io at da7e96932): `held process_memory.rs:2332
   4339/4339/4340/4340 map 4340`. The prediction held: one page copied on a write after a
   fork, between the baseline and the midpoint, mapped to the end by a live process.

process_memory.rs:2332 is `resolve_cow_write`'s copy. The case runs in a child the suite
runner forks, and the two share their pages until one writes. The runner redraws its strip
at 66 ms intervals while it waits (`FRAME_MS`, libs/libbreenix/src/suite.rs `wait_exit`),
and the case ran 204 to 225 ms, so the runner's first redraw after the fork can fall inside
the measured cycles; the case's own process can also first write a page it shares with
the runner there. The rule failed any frame held at any site but the slab page source, so
it counted the measurers' own copies as frames the window cycles kept. The commit that
moved such a copy into the measured interval is not isolated (churn last passed on 2
December at 51377924e in 210 ms; the runner's wait loop is unchanged since), so the call
is R.

Fix:

- 80a268b20 (kernel): both architectures' copy paths allocate through
  `cow_stats::allocate_copy`, so the frames census names each copy at
  memory/cow_stats.rs; each address space counts its copies
  (`ProcessPageTable::cow_copies`); /proc/<pid>/status reports it as `CowCopies:`.
  The x86 edit in kernel/src/interrupts.rs (Tier 2) changes the copy's allocation call
  and adds the count, and adds no logging, lock or allocation.
- 85842b423: drops the module import that the copy site replaced (an x86-64 build warning).
- 509c76f69 and d90ec2c99 (case): the copy site may end above its fewest earlier frames
  by no more than the copies the case process and its runner counted, from the last
  point that held the fewest to the end. Frames at that site beyond those copies, and
  frames at any other site, fail as before. Since 2387e68e2 each count is read with its
  point's census (below).
- `tests/breengel_churn_reading_test.py`: a counted copy passes (red on the case at
  da7e96932), an uncounted copy fails, two copies with one counted fail, a copy the
  runner takes during the end's releases passes (red on 509c76f69), and the status row is
  read. The stand-in serves each status file by path, so a case that drops the runner's
  count fails 2 tests. 37 of 37 here.

Other-family review (gpt-6.2-sol, high) of 80a268b20 and 509c76f69, answered in one round
(d90ec2c99):

- Major 2, fixed: the end's count was read before its sample's releases, so a runner copy
  during them was in the census and not the count. Test added, red on 509c76f69.
- Major 3, fixed: the status buffer and paths were made after VmSize's baseline, so a new
  malloc arena for them could fail the VmSize check. They are now made before it. The
  stand-in's VmSize is constant, so no host test reaches this; the fix is an ordering.
- Major 1, rebutted: a free elsewhere at the copy site can offset a frame the cycles keep
  there, because the census counts frames per site, net. The rule before this change has
  the same exposure (a kept frame beside such a free reads 3/3/3/3 and passes it); the
  allowance credits only copies the measurers counted.
- Minors: the host test now reads the status files through the case's own code (fixed);
  the unused import (fixed, 85842b423); a first write to an absent private file page takes
  its frame at memory/anon_map.rs without a count, which the reviewer found no churn path
  reaching (noted, no change).

Review of 519f1a4c1 on the PR, answered in one round (DEV-295(5)):

- Major, fixed in 2387e68e2: the copy count was read after `sample_point` returned, which
  is after the stamp's op 6 that follows the census, so the count and the census it
  adjusts came from different instants. `sample_point` now reads the count before the
  first MemFree sample and after the last, and takes a try only when both agree, as it
  does for MemFree. Check first: the reviewer's two schedules (a runner copy on the
  midpoint's stamp op 6, which failed a clean run; a kept uncounted copy beside a runner
  copy on the end's stamp op 6, which passed) were red on 519f1a4c1 and pass here; the
  host test is 39 of 39.
- Six Minors and two Nits: not changed in this round.
- Not re-booted: the fix changes when the case reads a counter, not what any kernel path
  does, and lands on its deterministic host test (DEV-339(3)). The breengel verdict below
  is boot 3's, at d90ec2c99.

Builds at the final code: x86-64 kernel, production profile 0 warnings; x86-64 kernel with
boot_tests, testing and external_test_bins, 1 warning (dead code: method `has_waiters`, in
kernel/src/drivers/block_wait.rs, a file this branch does not change); ARM64 kernel
production profile and the suite image 0 warnings apart from the toolchain's
future-incompatibility note on `core`; suite-breengel for x86-64 and ARM64, 0 warnings.

## Step 4: the boot-stack test (#3687 Minor, dbe305abf)

Cherry-picked as c652873b0. On main's production ARM64 kernel the new check reads
`boot.S hands kernel_main SP 0xffff000043200000: __boot_thread_stack, 1048544 bytes` and
kernel_main uses 89,168 bytes: exit 0. On a copy whose boot.S literal is patched to hand
over the old 64 KiB `__boot_stack` (one .text.boot literal), it reads 65,536 bytes with
-23,632 free: exit 1. The old check (the commit before it) passes both kernels. The leaf
tests pass 14 of 14 on the new check and fail 5 on the old one.

## Re-runs and final verdicts

Boot 2, da7e96932, breengel and files-io: files-io 219 of 219 (lock-efault PASS);
breengel 400 of 401 (churn, the diagnostic above).

Boot 3, d90ec2c99, breengel (prediction written before it: 401 of 401, churn passing with
the copy site within the counted copies): breengel 401 of 401, windows/churn PASS in 226 ms,
memory reclaimed PASS. Scored with `scripts/suite-sequence.py score`: 1 of 1.

Scope of the re-runs. The files-io fix changes one files-io case. The churn fix's kernel commit
adds a last row to /proc/<pid>/status and renames the copy-on-write copy's frame site; the
copy path's behaviour is otherwise unchanged (the same allocation, plus a counter). The guest
programs that read /proc/<pid>/status (processes, memory, rust-std, signals, threads, time,
ipc, files-io, users-accounts, ui-testing and the suite stage) look their rows up by key,
and `git grep` for `process_memory.rs` and `interrupts.rs:` under userspace and libs
finds 0 matches (no guest reader of a copy site), so breengel is the one suite the
kernel change reaches by what it reads. Boot 3 ran it.

Structure preflight at the final code: `scripts/run-structure-tests.sh`, 110 of 110 suites.

### Final per-suite verdicts

| Suite | Cases | Verdict | Evidence |
|---|---|---|---|
| console | 89/89 | PASS | run 1 |
| directories | 117/117 | PASS | run 1 |
| processes | 154/154 | PASS | run 1 |
| signals | 126/126 | PASS | run 1 |
| time | 92/92 | PASS | run 1 |
| memory | 120/120 | PASS | run 1 |
| threads | 143/143 | PASS | run 1 |
| ipc | 140/140 | PASS | run 1 |
| terminals | 152/152 | PASS | run 1 |
| networking | 194/194 | PASS | run 1 |
| libc | 260/260 | PASS | run 1 |
| rust-std | 174/174 | PASS | run 1 |
| utilities | 194/194 | PASS | run 1 |
| sdk | 108/108 | PASS | run 1 |
| gpu | 170/170 | PASS | run 1 |
| breengel | 401/401 | PASS | boot 3, d90ec2c99 |
| ui-testing | 108/108 | PASS | run 1 |
| gui-apps | 74/74 | PASS | run 1 |
| files-io | 219/219 | PASS | boot 2, da7e96932 |

19 of 19 suites, 3,035 of 3,035 cases. Classes: R 2 (files-io fcntl/lock-efault and
breengel windows/churn, each a defect in the case, churn's needing a kernel count to fix
without loosening the rule), T 0, P 0. No case needs hardware this target lacks.

