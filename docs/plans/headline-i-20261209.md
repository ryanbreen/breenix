# Headline i: the OS table on main 0ec7bbf20 (DEV-331(2))

Headline i is the Breenix/Linux OS table on main `0ec7bbf20` on the ARM64 QEMU
rig at bbench probe version 6, with three resume warm-up samples. It is one paired
sitting of the full row set, 21 pairs of round size 12, as for headline h. The OS
table's geomean is **0.927 [0.882, 0.971]** over 13 rows. Headline h was 0.973
[0.907, 1.017] over the same 13 rows. Above 1, Breenix is slower.

The instrument is the one h used. `git diff 21b1b0ccb 0ec7bbf20 -- userland/bbench`
lists 0 files (h's main against i's), and both sidecars record `probeVersion` 6
and `resumeWarmup` 3, so each row compares like for like. Five pull requests
landed in the span, 5 of 5 kernel changes: #3676 (BreenFS land once), #3677
(fork-exec), #3679 (sequential write), #3678 (BreenFS teardown 5) and #3681
(BreenFS small files).

## The sitting

- Series: `hl-main-0ec7bbf20-20261209-i-linux` and
  `hl-main-0ec7bbf20-20261209-i-breenix`. Both are recorded with
  `vigil-cli breenix bench record`.
- Before: h, `hl-main-21b1b0ccb-20261209-h2-linux` and `-breenix`.
- Built from a detached worktree at `0ec7bbf20` with the stage inputs RIG.md
  names. The kernel, image and four bbench binaries were stamped at that commit.
- `scripts/bench-qemu-arm64.sh run --run hl-main-0ec7bbf20-20261209-i --paired --count 21 --round-size 12`
  ran under the `breenix-bench-sitting` deploy lock, from 16:08 to 17:52 ET on
  9 December. No other Breenix workflow ran.
- Before each pair, a watcher outside the repository paused the rig until the
  host's 1-minute load was 9 or below. The section "Host load at each pair's
  start" explains how and gives the load at the start of each of the 21 pairs.
- Failed row-samples: Linux 0, Breenix 1. Breenix's `tcp-recv` sample 129
  (pair 11, row `network.tcp-host-to-guest`) failed with "The peer refused the
  connection (os error 111)" 56 µs after it started. The rig dropped ordinal 129
  from both guests, and pair 11 still contributes a ratio from its other 11
  samples. Headline d's sitting has one sample that failed the same way
  (`tcp-recv-223`). This lane did not find the cause.
- 37 of the 38 reported rows have 21 rounds. `compile.bcc` has 1, because the
  rig samples it once, in pair 1.
- Computed with
  `python3 userland/bbench/geomean.py I_LINUX I_BREENIX --before H_LINUX H_BREENIX`
  (10,000 bootstrap draws over rounds, seed 311).

## Table geomeans

"Since h" applies the row rule to each table: a table moved only when its
interval and h's do not overlap.

| Table | i geomean [95%] | i median | rows | h geomean [95%] | Since h |
| --- | ---: | ---: | ---: | ---: | --- |
| OS (headline) | 0.927 [0.882, 0.971] | 1.046 | 13 | 0.973 [0.907, 1.017] | no change |
| User-space compute | 1.033 [1.024, 1.044] | 1.012 | 7 | 1.018 [1.008, 1.024] | no change (the intervals overlap by 0.0003: 1.0236 against 1.0239) |
| Toolchain | 0.914 [0.887, 0.929] | 1.033 | 10 | 0.944 [0.918, 0.955] | no change |
| SSH stack | 0.546 [0.539, 0.559] | 0.785 | 3 | 0.536 [0.518, 0.546] | no change |
| Phases of OS rows (not distinct measurements) | 1.091 [1.013, 1.156] | 1.210 | 5 | 1.077 [0.996, 1.157] | no change |

The table "OS work with unmatched user code" has no rows at version 6, as in h.

## The OS table, ranked

Each ratio is the rig's paired median, the median of 21 round ratios. "Moved"
means the 95% bootstrap intervals of i and h do not overlap; otherwise the row
reads "no change".

| Rank | Row | i ratio [95%] | h ratio [95%] | Since h | PR in the span aimed at the row |
| ---: | --- | ---: | ---: | --- | --- |
| 1 | `disk.walk-teardown` | 1.821 [1.791, 1.871] | 2.595 [2.549, 2.654] | moved, lower | #3678 |
| 2 | `disk.sequential-write` | 1.315 [1.094, 1.436] | 1.347 [1.249, 1.455] | no change | #3679 |
| 3 | `disk.sequential-read` | 1.312 [1.019, 1.572] | 1.194 [0.936, 1.422] | no change | |
| 4 | `process.fork-exec` | 1.266 [1.209, 1.361] | 1.544 [1.490, 1.597] | moved, lower | #3677 |
| 5 | `disk.small-files-sync` | 1.205 [1.165, 1.234] | 1.561 [1.485, 1.784] | moved, lower | #3681 |
| 6 | `memory.driver-map-touch` | 1.171 [1.065, 1.413] | 1.113 [0.807, 1.337] | no change | |
| 7 | `network.tcp-guest-to-host` | 1.046 [1.027, 1.062] | 1.045 [1.035, 1.050] | no change | |
| 8 | `network.tcp-host-to-guest` | 0.963 [0.952, 0.981] | 0.963 [0.942, 0.976] | no change | |
| 9 | `memory.anonymous-touch-descending` | 0.844 [0.811, 0.865] | 0.824 [0.777, 0.859] | no change | |
| 10 | `disk.walk` | 0.817 [0.800, 0.832] | 0.810 [0.803, 0.823] | no change | |
| 11 | `process.getpid` | 0.761 [0.753, 0.768] | 0.736 [0.732, 0.738] | moved, higher | 0 of the 5 |
| 12 | `memory.anonymous-touch` | 0.396 [0.380, 0.414] | 0.400 [0.370, 0.410] | no change | |
| 13 | `disk.fsync` | 0.319 [0.300, 0.337] | 0.319 [0.297, 0.328] | no change | |

Rows above 1.2 in i: walk-teardown, sequential-write, sequential-read, fork-exec,
small-files-sync. In h, sequential-read (1.194) was below 1.2 and the other four were above it.

## Rows that moved since h, and the PR on each

Pooled medians from each series show which side moved. Each guest has 252
samples per row:

| Row | unit | h Linux | i Linux | h Breenix | i Breenix |
| --- | --- | ---: | ---: | ---: | ---: |
| `disk.walk-teardown` | s | 0.03332 | 0.03274 | 0.08559 | 0.05868 |
| `process.fork-exec` | ms per child | 0.0754 | 0.07381 | 0.1155 | 0.09348 |
| `disk.small-files-sync` | s | 0.08605 | 0.08522 | 0.1334 | 0.1019 |
| `process.getpid` | ms per 1M | 114.9 | 115.1 | 84.39 | 87.62 |
| `memory.malloc-1t` | ms | 5.663 | 5.675 | 5.784 | 6.121 |
| `memory.malloc-4t` | ms | 5.879 | 5.888 | 6.412 | 6.715 |
| `disk.sequential-write` (no change) | s | 0.3604 | 0.3587 | 0.4991 | 0.4672 |

- **`disk.walk-teardown`, 2.595 to 1.821 (lower): #3678.** Breenix went from
  85.6 to 58.7 ms, and Linux stayed flat (33.3 to 32.7 ms). #3678 deletes a
  closed, data-less file in place at unlink. Its own sitting moved this row from
  2.406 to 1.422. #3676 also changed BreenFS in the span, but its own sitting
  read this row as no change.
- **`process.fork-exec`, 1.544 to 1.266 (lower): #3677.** Breenix went from
  115.5 to 93.5 µs per child, and Linux stayed flat (75.4 to 73.8 µs). #3677
  paces the idle loop's ASID census and keeps a fork child on its parent's CPU.
  It is the only change in the span on the fork, exit or scheduler path.
- **`disk.small-files-sync`, 1.561 to 1.205 (lower): #3681.** Breenix went from
  133.4 to 101.9 ms, and Linux stayed flat (86.1 to 85.2 ms). #3681 stops
  another process's fsync from checkpointing a create burst. Its own sitting
  read 1.779 to 1.123 and called it "no change" because its before half was
  bimodal. Over 21 pairs the move is clear. #3676 and #3678 also changed BreenFS
  in the span, and their own sittings read this row as no change.
- **`process.getpid`, 0.736 to 0.761 (higher): no PR in the span is aimed at
  it.** Breenix went from 84.4 to 87.6 ms per million calls (3.8% slower), and
  Linux stayed flat (114.9 to 115.1 ms). The instrument did not change. The only
  production scheduler change in the span is #3677's fork-child placement, but
  #3677's own sitting read getpid as no change. This report does not attribute
  the move. A paired sitting of getpid and malloc-1t at `7c6cdb82e` against
  `72a7e5d2a`, the merges on either side of #3677, would show whether #3677 caused it.

`disk.sequential-write` did not move by the interval rule. Breenix's pooled median
went from 499 to 467 ms (6% faster) and Linux's stayed flat. The paired
interval is wide (1.094 to 1.436), and it overlaps h's. #3679's own sitting moved
the row from 1.108 to 0.918.

## The other tables' moves

- **User-space compute.** `memory.malloc-1t` went from 1.008 [0.994, 1.017] to 1.053
  [1.044, 1.068], and `memory.malloc-4t` from 1.072 [1.009, 1.095] to 1.132
  [1.115, 1.168]. Both are higher. The Breenix side moved, malloc-1t from 5.78
  to 6.12 ms and malloc-4t from 6.41 to 6.72 ms, and Linux stayed flat. The span
  changes 0 files under `libs`, `userspace` or `userland`, so the guest's libc
  and bbench are unchanged and the kernel is what changed on that side. Together with getpid,
  three rows that spend their time in user code or syscalls slowed by 4% to 6% on
  Breenix alone. This report does not attribute it. The other rows in the table
  read "no change", and the table's geomean is also "no change".
- **Toolchain.** No row changed. `compile.bcc` reads "moved" (1.045 to 0.966),
  but it is one sample on each side, and its interval is that single sample, so
  this is not a move.
- **SSH stack and Phases.** No row changed.

## Lane sittings and headline i

Each lane measured its change in a short paired sitting of a few rows. The levels
those sittings read differ from the full-row headline on both sides of the change.
So a lane's before-to-after difference carries over to the headline, but its
levels do not:

| Row | Lane | Lane before | Lane after | h | i |
| --- | --- | ---: | ---: | ---: | ---: |
| `disk.walk-teardown` | #3678 | 2.406 | 1.422 | 2.595 | 1.821 |
| `process.fork-exec` | #3677 | 1.250 | 1.116 | 1.544 | 1.266 |
| `disk.small-files-sync` | #3681 | 1.779 | 1.123 | 1.561 | 1.205 |
| `disk.sequential-write` | #3679 | 1.108 | 0.918 | 1.347 | 1.315 |

## Host load at each pair's start

The rig waits for a 1-minute load at or below 9 only before each guest boot.
Both boots started below it: Linux at 6.55, Breenix at 6.06. For this sitting,
a watcher outside the repository gated each pair as well. When a pair's last round
ended (for pair 1, when its first round started), it paused the rig process with
SIGSTOP. It did this only while no SSH sample was outstanding, so no sample's
subprocess timeout could run out during a hold. It then waited for a 1-minute load at or
below 9, no backup running, and the hour outside the 02:00 to 02:20 ET window, and
resumed the rig with SIGCONT. Guest-side timing is unchanged.

A pause can land after the rig has resumed the leading guest, at the latest after
that guest's first warm-up sample. So in the four held pairs (6, 15, 19 and 21),
the leading guest may have been idle rather than paused through the hold. Its
remaining warm-up samples still ran before any timed sample. Loads are the 1, 5 and 15-minute averages from
`sysctl -n vm.loadavg`. Times are ET.

| Pair | Lead | Pair start | Load at gate check | Hold | Load at pair start | Load at second round's start |
| ---: | --- | --- | --- | ---: | --- | --- |
| 1 | Linux | 16:08:58 | 5.82 8.08 8.48 | 0 s | 5.82 8.08 8.48 | 7.20 7.67 8.23 |
| 2 | Breenix | 16:13:51 | 8.48 8.12 8.34 | 0 s | 8.48 8.12 8.34 | 5.58 7.21 7.96 |
| 3 | Linux | 16:18:22 | 7.33 6.90 7.67 | 0 s | 7.33 6.90 7.67 | 7.11 7.08 7.63 |
| 4 | Breenix | 16:22:51 | 5.54 6.57 7.36 | 0 s | 5.54 6.57 7.36 | 4.90 6.07 7.06 |
| 5 | Linux | 16:27:23 | 7.00 6.56 7.09 | 0 s | 7.00 6.56 7.09 | 6.06 6.55 7.01 |
| 6 | Breenix | 16:32:37 | 13.91 8.48 7.65 | 45 s | 7.99 7.66 7.39 | 7.17 7.48 7.35 |
| 7 | Linux | 16:37:11 | 7.82 7.17 7.21 | 0 s | 7.82 7.17 7.21 | 4.42 6.25 6.85 |
| 8 | Breenix | 16:41:49 | 5.86 5.89 6.60 | 0 s | 5.86 5.89 6.60 | 6.10 6.27 6.67 |
| 9 | Linux | 16:46:24 | 4.29 5.60 6.34 | 0 s | 4.29 5.60 6.34 | 4.69 5.29 6.08 |
| 10 | Breenix | 16:51:02 | 5.89 5.62 6.11 | 0 s | 5.89 5.62 6.11 | 7.17 6.32 6.32 |
| 11 | Linux | 16:55:33 | 6.19 5.93 6.14 | 0 s | 6.19 5.93 6.14 | 5.84 5.96 6.13 |
| 12 | Breenix | 16:59:47 | 5.03 5.71 6.01 | 0 s | 5.03 5.71 6.01 | 3.53 4.93 5.66 |
| 13 | Linux | 17:03:59 | 6.53 5.55 5.78 | 0 s | 6.53 5.55 5.78 | 5.30 5.57 5.77 |
| 14 | Breenix | 17:08:10 | 4.14 5.09 5.55 | 0 s | 4.14 5.09 5.55 | 5.50 5.18 5.52 |
| 15 | Linux | 17:12:44 | 9.47 6.80 6.10 | 15 s | 8.57 6.73 6.09 | 7.93 7.49 6.52 |
| 16 | Breenix | 17:17:13 | 5.72 6.79 6.36 | 0 s | 5.72 6.79 6.36 | 6.64 6.82 6.43 |
| 17 | Linux | 17:21:37 | 7.74 7.23 6.65 | 0 s | 7.74 7.23 6.65 | 6.58 7.01 6.66 |
| 18 | Breenix | 17:26:07 | 4.86 6.33 6.44 | 0 s | 4.86 6.33 6.44 | 5.92 6.04 6.29 |
| 19 | Linux | 17:36:28 | 10.81 7.38 6.75 | 347 s | 8.48 18.68 14.28 | 4.34 12.98 12.67 |
| 20 | Breenix | 17:41:01 | 5.82 10.64 11.77 | 0 s | 5.82 10.64 11.77 | 26.33 16.29 13.75 |
| 21 | Linux | 17:46:49 | 9.22 13.08 12.89 | 15 s | 8.44 12.71 12.77 | 8.64 11.37 12.22 |

21 of 21 pairs started at a 1-minute load of 9 or below. Load from processes outside
Breenix rose twice inside a round, though, and the gate does not cover that:

- It began during the last seconds of pair 18's Linux round (17:28 to 17:30)
  and peaked near 60 during pair 19's hold.
- Pair 20's Linux round started at 26.33.

With those rounds left out, each table's geomean and its interval are:

| Table | 21 rounds | Without 18 | Without 20 | Without 18 and 20 |
| --- | --- | --- | --- | --- |
| OS | 0.927 [0.882, 0.971] | 0.928 [0.884, 0.972] | 0.922 [0.875, 0.960] | 0.922 [0.875, 0.964] |
| User-space compute | 1.033 [1.024, 1.044] | 1.034 [1.022, 1.046] | 1.032 [1.021, 1.041] | 1.033 [1.018, 1.043] |
| Toolchain | 0.914 [0.887, 0.929] | 0.913 [0.884, 0.926] | 0.916 [0.892, 0.930] | 0.914 [0.888, 0.928] |
| SSH stack | 0.546 [0.539, 0.559] | 0.548 [0.538, 0.559] | 0.544 [0.538, 0.556] | 0.545 [0.538, 0.558] |
| Phases | 1.091 [1.013, 1.156] | 1.089 [1.002, 1.158] | 1.085 [1.002, 1.144] | 1.079 [0.991, 1.147] |

In 5 of 5 tables, every leave-out geomean is within 0.012 of the 21-round number,
and the OS geomean is within 0.005. The leave-out numbers come from
`geomean.py`'s own `load` and `summary` with the named rounds removed. Removing
a round that does not exist reproduces the 21-round output exactly.

## Deviations from the brief

- The rig gates load only before guest boots, and this lane changes no bench code.
  So each pair was gated by an external watcher that paused and resumed the rig
  process, as described above. It is not a change to the rig.
- The brief's general rule of before and after halves, 3 pairs, does not apply
  to a headline. As in h, i is one 21-pair sitting on main, and h's recorded
  series is the before.
