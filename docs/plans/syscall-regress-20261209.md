# getpid and malloc slowdown between headlines h and i (DEV-332(2))

Headline i (`docs/plans/headline-i-20261209.md`) read three rows slower on
Breenix than headline h, with Linux flat: `process.getpid` 84.4 to 87.6 ms per
million calls (0.736 to 0.761), `memory.malloc-1t` 5.78 to 6.12 ms (1.008 to
1.053) and `memory.malloc-4t` 6.41 to 6.72 ms (1.072 to 1.132). h measured main
`21b1b0ccb` and i measured `0ec7bbf20`.

**Result.** Of the span's five merges, one changes a path these rows run:
#3677's fork-child placement, which moves bbench's commands to CPU0. It
does not separate on any of the three rows in its bisect sitting. In one
interleaved sitting of the six commits, getpid steps up at #3678 and
malloc-1t at #3681. Both are BreenFS-only merges, and neither row makes a
file call. Per sample, the kernel's counters for malloc-1t agree within 2
context switches across 5 halves of the span. The
getpid step coincides with a reshuffle of the kernel's syscall-path code
layout. At #3681, bbench's malloc path has the same placement as at
`72a7e5d2a`, which reads lower, so the malloc-1t step is on the kernel or
system side and is not attributed to a mechanism. malloc-4t did not
separate at any commit. This lane makes no code change; see section 6.

## 1. The kernel diff, read first

`git diff 21b1b0ccb..0ec7bbf20 -- kernel` spans #3676, #3677, #3679, #3678 and
#3681. By path:

- **Profile instrument** (`profile/`, and the calltrace records added to
  `exception.rs` `handle_irq`, `gic.rs` `send_sgi`, `scheduler/rq.rs` and
  `scheduler/rq/arm64.rs`). Each is `cfg(feature = "profile")`, and
  `kernel/src/lib.rs` compiles `profile` only with that feature, which the
  rig's production kernel build does not enable.
- **BreenFS** (#3676, #3678, #3679, #3681: `vfs.rs`, `ops.rs`, `commit.rs`,
  `journal.rs` and the rest). These run on file syscalls and in the commit
  worker. Neither getpid nor the malloc loop makes a file syscall. They could
  reach those rows only as background work in a sample's window. The receipts
  rule that out: across headline i's 252 Breenix samples of each row, the
  block cache's device writes and flushes moved in 5 getpid samples, 1
  malloc-1t sample and 0 malloc-4t samples (h: 0, 2 and 0).
- **#3677, census pacing** (`serial_line.rs`). The idle loop calls
  `write_notices_from_thread` on each pass. It now also tests
  `census_overdue` (two atomic loads and a tick read) and writes a due census
  only 20 ticks after the ask, or ahead of the next record. It runs only on
  idle CPUs, not on the syscall, fault or tick path of a busy CPU. On the rig,
  each SSH command's bsshd audit line is such a record, so a census due from
  one sample's exits is written ahead of the next command's audit line, before
  that command runs. Headline i's serial log has 13,646 census lines, against
  41,636 in h's.
- **#3677, fork-child placement** (`scheduler.rs` `add_thread_inner`,
  `scheduler/placement.rs`). This runs once per fork, at the child's
  publication. On aarch64, a fork child whose parent is alone on its CPU is
  queued behind the parent there, unannounced.
  - Does it also put a new thread on its parent's CPU? No. Thread creation
    publishes through `spawn_admitted` (`syscall/clone.rs`), which is
    `Placement::Back` and reaches `least_loaded_cpu` as before. Only
    `spawn_front_admitted` (the fork paths in `syscall_entry.rs` and
    `syscall/handlers.rs`) passes `front`. So malloc-4t's workers are placed
    as before.
  - It does move bbench itself. Each sample is an SSH command. bsshd's
    listener forks the connection, the connection forks the command, and each
    child now stays on its parent's CPU. The receipts' per-CPU busy ticks
    (`/proc/stat` `cpuN`) name the CPU that ran each getpid sample. In h, the
    252 samples ran on CPUs 0, 1, 2 and 3 (64, 74, 81 and 33 samples). In i, 235
    ran on CPU0, the CPU that takes the virtio SPIs (`/proc/interrupts`). In
    #3677's own interleaved sitting, main ran getpid on CPU1 (46 of 48) and the
    head ran it on CPU0 (45 of 48), 76.7 against 77.9 ms.
  - The cost of CPU0 itself is small. Within h, CPU0's samples have a median
    of 84.79 ms, against 84.20 to 84.45 ms on CPUs 1 to 3.
  - malloc-1t does not follow the CPU. In i, its samples take 6.06 to 6.22 ms
    whether the worker ran on CPU0 or CPU1, and in h 5.15 to 5.95 ms on any
    CPU.

## 2. The bisect sitting at #3677

One sitting, 6 pairs per half, each half with its own Linux run, in the rig's
paired mode. Paired medians with 95% bootstrap intervals:

| Row | `7c6cdb82e` (before #3677) | `72a7e5d2a` (#3677) | Verdict |
| --- | --- | --- | --- |
| getpid | 0.758 [0.749, 0.763] | 0.759 [0.743, 0.770] | no change |
| malloc-1t | 0.997 [0.929, 1.010] | 0.973 [0.914, 1.002] | no change |
| malloc-4t | 1.066 [0.879, 1.163] | 1.064 [1.009, 1.119] | no change |

#3677 does not separate on any of the three rows. In this sitting `7c6cdb82e`
ran getpid on CPU1 (47 of 48 samples) and `72a7e5d2a` on CPU0 (44 of 48), and
both read about 78 ms.

A control half of `72a7e5d2a`, built in a second worktree, read getpid 0.805
[0.739, 0.828], malloc-1t 1.019 and malloc-4t 1.106, 3 of 3 rows no change
against the first. Within that half, Breenix getpid drifted from 78 to 96 ms (round
ratios 0.744, 0.735, 0.810, 0.831, 0.824, 0.801), and its Linux rose from 106
to between 113 and 125 ms in pairs 5 and 6. Both systems slowing together
points to the host. The per-pair load gate does not see this.

## 3. The span sitting

Since #3677 did not separate, one sitting covered the span's 5 merges: h's
and i's commits at both ends in ABBA order, and the four commits between
them. 6 pairs per half, each half with its own Linux run:

| Half | getpid | malloc-1t | malloc-4t |
| --- | --- | --- | --- |
| h `21b1b0ccb` (1st) | 0.748 [0.723, 0.790] | 1.023 [0.997, 1.066] | 1.140 [0.876, 1.179] |
| `7c6cdb82e` | 0.725 [0.717, 0.737] | 0.988 [0.980, 1.012] | 0.992 [0.777, 1.137] |
| `72a7e5d2a` (#3677) | 0.734 [0.719, 0.783] | 1.020 [0.920, 1.062] | 1.079 [1.044, 1.242] |
| `3ee95ecae` (#3679) | 0.732 [0.688, 0.743] | 1.021 [0.976, 1.068] | 1.034 [0.994, 1.074] |
| `8c85c0f4f` (#3678) | 0.757 [0.744, 0.769] | 1.016 [1.005, 1.034] | 1.074 [0.953, 1.184] |
| i `0ec7bbf20` (#3681, 1st) | 0.758 [0.750, 0.761] | 1.059 [1.042, 1.082] | 1.071 [0.928, 1.149] |
| i `0ec7bbf20` (2nd) | 0.762 [0.754, 0.766] | 1.070 [1.057, 1.085] | 1.069 [0.905, 1.151] |
| h `21b1b0ccb` (2nd) | 0.739 [0.733, 0.744] | 1.012 [1.005, 1.033] | 1.140 [0.849, 1.166] |

Breenix paired-sample medians, in the same order (getpid / malloc-1t /
malloc-4t, ms): 81.24 / 5.613 / 6.558, 83.77 / 5.758 / 6.489, 85.9 / 5.896 /
6.875, 85.15 / 6.108 / 6.775, 87.92 / 5.886 / 6.668, 88.85 / 6.218 / 6.733,
88.03 / 6.143 / 6.774, 85.4 / 5.875 / 6.602.

- **getpid** separates between h's second half and both i halves. Between
  adjacent commits it separates only at #3678: `3ee95ecae`'s interval ends at
  0.743 and `8c85c0f4f`'s starts at 0.744. #3678 is BreenFS teardown work.
- **malloc-1t** separates between h's second half and both i halves, and at
  #3681 (`8c85c0f4f` [1.005, 1.034] against i's [1.042, 1.082] and [1.057,
  1.085]). #3681 is BreenFS small-file work.
- **malloc-4t** separates in 0 of the 7 adjacent comparisons and not between
  h and i. Both h halves read 1.140, above i's.

Per sample, the kernel does the same work in the 5 halves compared. A
malloc-1t sample's median makes 55 syscalls and 6 mapping faults, takes 6
busy ticks and 21 to 23 context switches, whether at `3ee95ecae`,
`8c85c0f4f`, i (both halves) or h (second half).
So the extra time is the same work done more slowly, not more work.

In the earlier paired series kept by the rig, getpid also moves without a
syscall-path change. #3681's own sitting read 0.760 before and 0.733 after. Headlines a to i
read 0.732, 0.760, 0.778, 0.741, 0.744, 0.752, 0.759, 0.736 and 0.761. Three
sittings of commit `500778968` read 0.742, 0.750 and 0.749. malloc-1t read
0.772 in headline g and 1.008 in h.

## 4. Code layout on the two paths

Each half boots its own kernel and its own bbench build, so the code layout
on both sides of the syscall differs from half to half.

**bbench.** The image installs the `bbench`-profile binary
(`target/aarch64-breenix/bbench/bbench`). Its layout depends on the build
directory: the absolute worktree path reaches cargo's metadata and the
rustc symbol hashes, and the rig's build does not remap it. It is effectively
fixed per build tree and varies between trees. On the paths these rows run:

| Symbol | h | `7c6` | `72a` | `3ee` | `8c8` | i | `72a` control |
| --- | --- | --- | --- | --- | --- | --- | --- |
| getpid loop | `…5da8` | `…5d5c` | `…5da8` | `…5da8` | `…5da8` | `…5da8` | `…5d94` |
| `__rust_alloc` | `…1000` | `…103c4` | `…1000` | `…1000` | `…1000` | `…1000` | `…1000` |
| `malloc` | `…2c17c` | `…2c17c` | `…2c180` | `…2c180` | `…2c17c` | `…2c180` | `…2c168` |
| libc `allocate` | `…2c184` | `…2c184` | `…2c188` | `…2c188` | `…2c184` | `…2c188` | `…2c170` |
| `free` | `…2c3c4` | `…2c3c4` | `…2c3c8` | `…2c3c8` | `…2c3c4` | `…2c3c8` | `…2c3b0` |

Between the `72a7e5d2a` and i builds, 51 of the uniquely named text symbols
differ in place or size, and 51 of 51 sit at `0x4000e6e4` or above: slice sort, `str` and network-address parsing,
none of which the malloc loop runs. bbench's malloc path is placed the same
in both builds, yet `72a7e5d2a` reads malloc-1t 1.020 and 0.973 and i reads
1.059 and 1.070. And the getpid loop sits at `…5da8` on both sides of the
getpid step at #3678. So neither step comes from bbench's layout.

**Kernel.** Its layout does not depend on the build path: two kernels from
one commit built in different worktrees have the same symbol addresses. It
moved at 5 of the 5 kernel commits compared here. The functions on the getpid path, as offsets
within their 64-byte lines:

| Function | h | `7c6` | `72a` | `3ee` | `8c8` | i |
| --- | --- | --- | --- | --- | --- | --- |
| `syscall_entry_from_el0` (asm) | @40 | @40 | @8 | @8 | @20 | @56 |
| `rust_syscall_handler_aarch64` | @28 | @28 | @8 | @8 | @48 | @56 |
| `sys_getpid` | @0 | @44 | @40 | @4 | @12 | @52 |
| `check_need_resched_and_switch_arm64` | @24 | @24 | @12 | @12 | @40 | @48 |

The getpid step at #3678 coincides with the handler moving from @8 to @48
and the resched check from @12 to @40, while bbench's loop and the kernel's
per-sample work stay the same. This is a coincidence of timing, not a
measured mechanism. h, `7c6`, `72a` and `3ee` read 0.725 to 0.748 across
four different placements, so no single offset predicts the ratio.

For malloc-1t, the user side is excluded above, and the kernel's per-sample
work is identical. What remains is how fast the same kernel and user
instructions run: kernel code layout on the tick, syscall and fault paths, or
the placement of the physical frames under bbench's heap, which BreenFS's
boot-time memory use can shift. Neither is a mechanism a merge in the span
added to the malloc path, and this lane did not separate the two.

## 5. What a headline comparison can resolve

Two headlines compare two kernels, each with its own layout, and two bbench
builds from different trees. Over these nine headlines and the sittings
above, getpid ranges 0.725 to 0.778 and malloc-1t 0.77 to 1.07 with no change
on either row's path. A move of 3 to 4% on these rows between headlines is
inside that range, and so is h to i.

## 6. Delivery and deviations

- Following the brief's branch for this outcome ("If the sittings show no
  merge in the span caused it, a draft with the evidence"), this is a draft
  PR carrying only this document.
- With no code change, there is no deterministic test, kernel build, gate
  boot or proof sitting to run; the bisect and span sittings above are this
  lane's sittings.
- A layout-stabilising change (for example, aligning the kernel's syscall
  entry path, or remapping bbench's build path) is a decision beyond this
  brief. It would remove a source of variation, but this evidence does not
  show that it would bring either row down.
