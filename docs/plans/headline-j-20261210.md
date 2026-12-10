# Headline j: the OS table on main 027197b56 (DEV-335(2)B)

Headline j is the Breenix/Linux OS table on main `027197b56` on the ARM64 QEMU
rig at bbench probe version 6, with three resume warm-up samples. It is one paired
sitting of the full row set, 21 pairs of round size 12, as for headlines h and i.
The OS table's geomean is **0.898 [0.830, 0.924]** over 13 rows. Headline i was
0.927 [0.882, 0.971] over the same 13 rows, so by the interval rule the headline
reads "no change". Above 1, Breenix is slower.

The instrument is the one i used. `git diff 0ec7bbf20 027197b56 -- userland/bbench`
lists 0 files (i's main against j's), and both sidecars record `probeVersion` 6
and `resumeWarmup` 3, so each row compares like for like. Four pull requests
landed in the span, 2 of them kernel changes:

- #3687 (boot stack): CPU 0's `kernel_main` runs on per-CPU slot 0's 1 MiB stack
  in place of the 64 KiB `.bss.boot` stack (`boot.S`, `linker.ld`, `main_aarch64.rs`).
- #3688 (search fingers): a BreenFS transaction keeps four level-1 search fingers,
  so a point search or range visit inside a finger's bounds reads two B-tree nodes
  at any height. Read path only.
- #3683 (headline i) and #3684 (getpid and malloc attribution) add documents only.

The span changes 0 files under `libs`, `userspace` or `userland`, so the guest's
libc and bbench source are unchanged.

## The sitting

- Series: `hl-main-027197b56-20261210-j-linux` and
  `hl-main-027197b56-20261210-j-breenix`. Both are recorded with
  `vigil-cli breenix bench record`.
- Before: i, `hl-main-0ec7bbf20-20261209-i-linux` and `-breenix`.
- Built from a detached worktree at `027197b56` with the stage inputs RIG.md
  names. The kernel, image and four bbench binaries were stamped at that commit,
  and the Breenix sidecar records that stamp.
- `scripts/bench-qemu-arm64.sh run --run hl-main-027197b56-20261210-j --paired --count 21 --round-size 12`
  ran under the `breenix-bench-sitting` deploy lock, from 06:00 to 07:34 ET on
  10 December, after the podcast window closed at 06:00. No other Breenix workflow ran.
- Both guests booted at a 1-minute load below 9 (Linux 4.40, Breenix 4.61).
  `bench-pair-gate.py` held the rig before each pair; the section "Host load at
  each pair's start" gives the load at the start of each of the 21 pairs.
- Failed row-samples: Linux 0, Breenix 0. 37 of the 38 reported rows have 252
  samples per guest and 21 rounds. `compile.bcc` has 1, because the rig samples it
  once, in pair 1.
- Computed with
  `python3 userland/bbench/geomean.py J_LINUX J_BREENIX --before I_LINUX I_BREENIX`
  (10,000 bootstrap draws over rounds, seed 311).

## Table geomeans

"Since i" applies the row rule to each table: a table moved only when its
interval and i's do not overlap.

| Table | j geomean [95%] | j median | rows | i geomean [95%] | Since i |
| --- | ---: | ---: | ---: | ---: | --- |
| OS (headline) | 0.898 [0.830, 0.924] | 0.967 | 13 | 0.927 [0.882, 0.971] | no change |
| User-space compute | 1.030 [1.022, 1.039] | 1.014 | 7 | 1.033 [1.024, 1.044] | no change |
| Toolchain | 0.922 [0.894, 0.942] | 1.061 | 10 | 0.914 [0.887, 0.929] | no change |
| SSH stack | 0.531 [0.524, 0.537] | 0.762 | 3 | 0.546 [0.539, 0.559] | moved, lower |
| Phases of OS rows (not distinct measurements) | 1.004 [0.936, 1.070] | 1.038 | 5 | 1.091 [1.013, 1.156] | no change |

The table "OS work with unmatched user code" has no rows at version 6, as in h and i.

## The OS table, ranked

Each ratio is the rig's paired median, the median of 21 round ratios. "Moved"
means the 95% bootstrap intervals of j and i do not overlap; otherwise the row
reads "no change".

| Rank | Row | j ratio [95%] | i ratio [95%] | Since i | PR in the span aimed at the row |
| ---: | --- | ---: | ---: | --- | --- |
| 1 | `disk.walk-teardown` | 1.798 [1.742, 1.861] | 1.821 [1.791, 1.871] | no change | #3688 |
| 2 | `disk.sequential-read` | 1.328 [0.885, 1.408] | 1.312 [1.019, 1.572] | no change | |
| 3 | `process.fork-exec` | 1.316 [1.217, 1.333] | 1.266 [1.209, 1.361] | no change | |
| 4 | `disk.small-files-sync` | 1.176 [1.151, 1.197] | 1.205 [1.165, 1.234] | no change | |
| 5 | `disk.sequential-write` | 1.149 [0.926, 1.244] | 1.315 [1.094, 1.436] | no change | |
| 6 | `network.tcp-guest-to-host` | 1.044 [1.042, 1.053] | 1.046 [1.027, 1.062] | no change | |
| 7 | `network.tcp-host-to-guest` | 0.967 [0.957, 0.983] | 0.963 [0.952, 0.981] | no change | |
| 8 | `memory.driver-map-touch` | 0.935 [0.765, 1.187] | 1.171 [1.065, 1.413] | no change | |
| 9 | `memory.anonymous-touch-descending` | 0.826 [0.804, 0.841] | 0.844 [0.811, 0.865] | no change | |
| 10 | `disk.walk` | 0.802 [0.789, 0.815] | 0.817 [0.800, 0.832] | no change | |
| 11 | `process.getpid` | 0.737 [0.736, 0.745] | 0.761 [0.753, 0.768] | moved, lower | neither #3687 nor #3688 |
| 12 | `memory.anonymous-touch` | 0.388 [0.361, 0.404] | 0.396 [0.380, 0.414] | no change | |
| 13 | `disk.fsync` | 0.324 [0.320, 0.329] | 0.319 [0.300, 0.337] | no change | |

Rows above 1.2 in j: walk-teardown, sequential-read, fork-exec. In i,
small-files-sync (1.205) and sequential-write (1.315) were also above it.

## Pooled medians, i against j

Pooled medians from each series show which side moved. Each guest has 252
samples per row. Both guests ran faster in j than in i on rows that neither
kernel change reaches: Linux's getpid by 7.5% and its user-space AES-256-GCM at
opt-level 3 by 7.4% (1,269 to 1,363 MB/s), Breenix's AES by 7.9% (1,254 to
1,353 MB/s). The paired ratios cancel a change that lands on both guests.

| Row | unit | i Linux | j Linux | i Breenix | j Breenix |
| --- | --- | ---: | ---: | ---: | ---: |
| `process.getpid` | ms per 1M | 115.1 | 106.5 | 87.62 | 80.09 |
| `disk.walk-teardown` | s | 0.03274 | 0.03090 | 0.05868 | 0.05691 |
| `disk.create` (phase) | s | 0.04463 | 0.04340 | 0.05629 | 0.05227 |
| `network.scp-upload` | s | 0.08616 | 0.08300 | 0.06847 | 0.06365 |
| `network.scp-download` | s | 0.1088 | 0.1043 | 0.08674 | 0.07818 |
| `disk.sequential-write` (no change) | s | 0.3587 | 0.3548 | 0.4672 | 0.4076 |
| `memory.driver-map-touch` (no change) | s | 0.002499 | 0.002418 | 0.003148 | 0.002211 |
| `process.fork-exec` (no change) | ms per child | 0.07381 | 0.07262 | 0.09348 | 0.09512 |

## Rows that moved since i, and the PR on each

### OS table

- **`process.getpid`, 0.761 to 0.737 (lower). Neither #3687 nor #3688 is aimed
  at it.** Its cross-headline range is 0.725 to 0.778
  (`docs/plans/syscall-regress-20261209.md`, section 5). j's 0.737 [0.736, 0.745]
  lies inside that range, 0.001 from h's 0.736. Breenix went from 87.6 to 80.1 ms
  per million calls (8.6% faster) and Linux from 115.1 to 106.5 ms (7.5% faster).
  #3687 changes the stack CPU 0 runs `kernel_main` on, and #3688 changes BreenFS's
  B-tree read path; getpid makes no file call and runs after boot. The kernel's
  layout moved again: the getpid-path functions sit at these offsets within their
  64-byte lines (`llvm-nm` on each stamped kernel; i's column matches #3684's):

  | Function | i | j |
  | --- | --- | --- |
  | `syscall_entry_from_el0` (asm) | @56 | @44 |
  | `rust_syscall_handler_aarch64` | @56 | @16 |
  | `sys_getpid` | @52 | @8 |
  | `check_need_resched_and_switch_arm64` | @48 | @56 |

  #3684 found that no single placement predicts the ratio, so this report does
  not attribute the move to the layout either. The pair ratios split: pairs 1-6
  have a median of 0.755 (i's: 0.756) and pairs 7-21 of 0.737 (i's: 0.767). This
  lane did not find what changed at pair 7.

No other OS row moved. `disk.walk-teardown`, the row #3688 aims at, reads "no
change" (next section). `disk.sequential-write` (1.315 to 1.149) and
`memory.driver-map-touch` (1.171 to 0.935) fell on the paired median, and
Breenix's pooled medians fell by 13% and 30%, but each row's interval is wide
and overlaps i's, so both read "no change". No PR in the span is aimed at either row.

### Other tables

- **SSH stack (table moved lower, 0.546 to 0.531).** `network.scp-upload` went from
  0.785 [0.781, 0.806] to 0.767 [0.747, 0.777], and `network.scp-download` from
  0.794 [0.777, 0.814] to 0.762 [0.755, 0.772]. Breenix's pooled medians fell by
  7.0% and 9.9%, Linux's by 3.7% and 4.1%. No PR in the span is aimed at these rows.
  The span's only BreenFS change is #3688, and these rows run on each guest's root
  (BreenFS on Breenix, RIG.md "Rows"), but this lane did not attribute the move.
  `ssh.round-trip` reads "no change".
- **Phases: `disk.create`, 1.275 [1.233, 1.293] to 1.194 [1.180, 1.224] (lower): #3688.**
  Breenix went from 56.3 to 52.3 ms and Linux from 44.6 to 43.4 ms. #3688 is the
  span's only BreenFS change, and its own paired sittings read this row 1.272 to
  1.197 over 6 pairs, the same step, called "no change" there because the 6-round
  intervals overlapped. Over 21 pairs the two intervals separate. This lane did not
  trace which of a create's B-tree searches the fingers serve. The Phases table's
  geomean reads "no change".
- **Toolchain.** No row changed. `compile.bcc` reads "moved" (0.966 to 1.067), but
  it is one sample on each side, and its interval is that single sample, so this is
  not a move.
- **User-space compute.** No row changed. `memory.malloc-1t` (1.053 to 1.044) and
  `memory.malloc-4t` (1.132 to 1.125) stay at i's level.

## disk.walk-teardown, pair by pair

Breenix walk teardown against accumulated state: each pair's median of its 12
samples (ms), Linux's median, and Breenix's `/proc/meminfo` Cached at the pair's
first walk sample (MiB), read from the receipts:

| Pair | i Breenix | j Breenix | j Breenix min-max | i Linux | j Linux | i Cached | j Cached | i pair ratio | j pair ratio |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 49.2 | 45.3 | 44.3-50.8 | 31.9 | 27.9 | 357 | 357 | 1.541 | 1.622 |
| 2 | 53.4 | 48.1 | 47.6-49.8 | 32.9 | 28.0 | 435 | 435 | 1.622 | 1.715 |
| 3 | 55.6 | 48.3 | 47.3-50.7 | 31.0 | 28.7 | 513 | 513 | 1.791 | 1.681 |
| 4 | 58.0 | 48.8 | 47.7-51.3 | 32.2 | 30.7 | 590 | 591 | 1.801 | 1.588 |
| 5 | 56.1 | 49.2 | 47.6-51.4 | 30.8 | 28.1 | 658 | 658 | 1.821 | 1.749 |
| 6 | 57.5 | 49.5 | 48.4-55.2 | 32.9 | 28.3 | 736 | 736 | 1.745 | 1.750 |
| 7 | 59.3 | 54.8 | 53.0-58.6 | 33.1 | 33.0 | 747 | 803 | 1.793 | 1.659 |
| 8 | 58.5 | 57.7 | 56.4-66.3 | 33.3 | 33.1 | 690 | 684 | 1.755 | 1.742 |
| 9 | 67.6 | 56.2 | 54.2-60.2 | 33.4 | 31.4 | 705 | 707 | 2.025 | 1.789 |
| 10 | 58.6 | 55.4 | 54.1-57.1 | 32.5 | 33.5 | 762 | 783 | 1.801 | 1.652 |
| 11 | 53.4 | 58.9 | 56.9-62.8 | 32.0 | 31.4 | 732 | 740 | 1.667 | 1.875 |
| 12 | 55.2 | 59.3 | 58.1-63.0 | 30.9 | 32.9 | 776 | 767 | 1.786 | 1.800 |
| 13 | 56.1 | 58.2 | 55.9-61.7 | 29.3 | 31.3 | 792 | 799 | 1.912 | 1.861 |
| 14 | 60.9 | 58.5 | 56.4-61.2 | 32.9 | 30.6 | 800 | 799 | 1.852 | 1.914 |
| 15 | 61.8 | 61.5 | 58.6-65.6 | 33.0 | 33.9 | 824 | 825 | 1.871 | 1.816 |
| 16 | 58.9 | 61.2 | 59.4-63.8 | 32.0 | 33.7 | 859 | 859 | 1.843 | 1.813 |
| 17 | 70.4 | 56.6 | 53.7-59.5 | 33.1 | 29.4 | 893 | 893 | 2.130 | 1.924 |
| 18 | 64.4 | 58.2 | 55.6-59.6 | 35.1 | 28.6 | 928 | 928 | 1.833 | 2.038 |
| 19 | 65.4 | 57.4 | 55.6-62.9 | 31.8 | 31.9 | 962 | 962 | 2.055 | 1.798 |
| 20 | 106.3 | 57.1 | 55.2-60.2 | 34.8 | 30.3 | 997 | 997 | 3.052 | 1.883 |
| 21 | 68.4 | 61.4 | 60.0-67.3 | 34.0 | 29.7 | 1031 | 1031 | 2.014 | 2.069 |

- **Pairs 1-6.** j's Breenix medians are 45.3 to 49.5 ms, a climb of 4.2 ms; i's
  were 49.2 to 58.0 ms, a climb of 8.8 ms over pairs 1-4. j's range matches #3688's
  after half (46.5 to 49.5 ms over its 6 pairs). The median of the six pair
  medians is 48.6 ms in j and 55.9 ms in i.
- **Pairs 7-21.** Breenix steps up at pair 7, from 49.5 to 54.8 ms, and stays
  at 54.8 to 61.5 ms; the median of those 15 pair medians is 58.2 ms in j and 60.9
  ms in i. Linux steps up at the same pair, from 28.3 to 33.0 ms, and stays at 28.6
  to 33.9 ms. #3688's sittings ran 6 pairs, so they did not reach this part of
  the sitting.
- **Cached** is within 56 MiB of i's in 21 of 21 pairs, so both sittings aged
  their volumes alike.
- **The row's paired median** is the median of the 21 pair ratios: pairs 1-6 have
  a median of 1.698 in j against 1.768 in i, and pairs 7-21 of 1.816 against 1.852.
  Linux's own teardown fell by 1.8 ms pooled in j (32.7 to 30.9 ms). The
  whole-sitting intervals overlap ([1.742, 1.861] against [1.791, 1.871]), so the row reads
  "no change". i's pair 20 (3.052) sat in a host-load episode that i's report records.

## Host load at each pair's start

The rig waits for a 1-minute load at or below 9 only before each guest boot.
`bench-pair-gate.py` gated each pair as well, as for i: when a pair's last round
ended (for pair 1, when its first round started), it paused the rig process with
SIGSTOP at a point where no SSH sample was outstanding, waited for a 1-minute
load at or below 9, no backup running, and the hour outside the 02:00 to 02:20 ET
window and the podcast window, and resumed the rig with SIGCONT. Guest-side timing
is unchanged.

"Hold" is the time from the gate's first stop attempt to its release. It includes
the time the gate spent waiting for an in-flight SSH sample before the stop took
(1 to 22 attempts). Three pairs were held for load: 12 (34 s), 15 (143 s) and
19 (21 s). In the other 18 pairs the load at the check was at or below 9 and the
hold was the stop itself, 0 to 8 s. A pause can land after the rig has resumed the
leading guest, at the latest after that guest's first warm-up sample, so in the
held pairs the leading guest may have been idle rather than paused through the hold;
its remaining warm-up samples still ran before any timed sample. Loads are the 1, 5
and 15-minute averages from `sysctl -n vm.loadavg`. Times are ET.

| Pair | Lead | Pair start | Load at gate check | Hold | Load at pair start | Load at second round's start |
| ---: | --- | --- | --- | ---: | --- | --- |
| 1 | Linux | 06:00:32 | 4.48 4.97 4.94 | 1 s | 4.48 4.97 4.94 | 7.52 5.60 5.16 |
| 2 | Breenix | 06:04:54 | 6.82 6.03 5.39 | 3 s | 6.82 6.03 5.39 | 4.78 5.60 5.30 |
| 3 | Linux | 06:09:03 | 6.16 5.58 5.31 | 8 s | 6.16 5.58 5.31 | 7.07 6.10 5.56 |
| 4 | Breenix | 06:13:06 | 6.16 6.31 5.73 | 3 s | 6.16 6.31 5.73 | 4.91 5.76 5.57 |
| 5 | Linux | 06:17:14 | 5.60 5.68 5.56 | 6 s | 5.60 5.68 5.56 | 4.67 5.49 5.52 |
| 6 | Breenix | 06:21:16 | 4.88 5.21 5.40 | 2 s | 4.88 5.21 5.40 | 9.25 6.28 5.76 |
| 7 | Linux | 06:25:21 | 5.72 6.16 5.80 | 0 s | 5.72 6.16 5.80 | 6.48 6.11 5.82 |
| 8 | Breenix | 06:29:46 | 8.48 6.83 6.13 | 3 s | 8.48 6.83 6.13 | 4.64 6.03 5.91 |
| 9 | Linux | 06:34:08 | 6.28 5.91 5.85 | 0 s | 6.28 5.91 5.85 | 5.60 5.95 5.89 |
| 10 | Breenix | 06:38:34 | 6.84 6.50 6.13 | 2 s | 6.84 6.50 6.13 | 6.66 6.41 6.13 |
| 11 | Linux | 06:43:03 | 6.16 6.20 6.08 | 7 s | 6.16 6.20 6.08 | 5.31 5.87 5.96 |
| 12 | Breenix | 06:48:00 | 9.39 7.11 6.43 | 34 s | 8.42 7.12 6.45 | 6.98 6.95 6.47 |
| 13 | Linux | 06:52:29 | 4.59 5.74 6.03 | 6 s | 4.59 5.74 6.03 | 6.58 6.00 6.08 |
| 14 | Breenix | 06:56:54 | 5.27 5.90 6.04 | 3 s | 5.27 5.90 6.04 | 6.03 6.09 6.10 |
| 15 | Linux | 07:03:41 | 10.89 7.67 6.71 | 143 s | 8.24 8.63 7.29 | 7.49 8.04 7.24 |
| 16 | Breenix | 07:08:07 | 7.74 7.82 7.25 | 2 s | 7.74 7.82 7.25 | 5.35 6.91 6.96 |
| 17 | Linux | 07:12:35 | 6.88 6.77 6.88 | 2 s | 6.88 6.77 6.88 | 4.97 6.16 6.62 |
| 18 | Breenix | 07:16:49 | 5.28 5.76 6.40 | 2 s | 5.28 5.76 6.40 | 6.22 5.76 6.30 |
| 19 | Linux | 07:21:25 | 9.24 7.15 6.77 | 21 s | 8.07 7.00 6.72 | 5.70 6.33 6.48 |
| 20 | Breenix | 07:25:35 | 6.08 6.37 6.48 | 1 s | 6.08 6.37 6.48 | 6.96 6.46 6.49 |
| 21 | Linux | 07:30:04 | 5.37 5.85 6.23 | 0 s | 5.37 5.85 6.23 | 8.10 6.84 6.57 |

21 of 21 pairs started at a 1-minute load of 9 or below (the highest, 8.48 at
pair 8). One second round started above 9: pair 6's Linux round, at 9.25. With
round 6 left out, each table's geomean and its interval are:

| Table | 21 rounds | Without 6 |
| --- | --- | --- |
| OS | 0.898 [0.830, 0.924] | 0.900 [0.837, 0.927] |
| User-space compute | 1.030 [1.022, 1.039] | 1.030 [1.021, 1.037] |
| Toolchain | 0.922 [0.894, 0.942] | 0.927 [0.901, 0.943] |
| SSH stack | 0.531 [0.524, 0.537] | 0.532 [0.526, 0.538] |
| Phases | 1.004 [0.936, 1.070] | 1.008 [0.948, 1.074] |

The leave-out numbers come from `geomean.py`'s own `load` and `summary` with
round 6 removed. Removing a round that does not exist reproduces the 21-round
output exactly.

## Deviations from the brief

- The brief's general rule of before and after halves, 3 pairs, does not apply
  to a headline. As in h and i, j is one 21-pair sitting on main, and i's recorded
  series is the before.
