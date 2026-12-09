# Headline h: the OS table on main 21b1b0ccb (DEV-327(2))

Headline h is the Breenix/Linux OS table on main `21b1b0ccb` on the ARM64 QEMU
rig at bbench probe version 6, with three resume warm-up samples. It is one paired
sitting: the full row set, 21 pairs of round size 12, as for headline g. The
OS table's geomean is **0.973 [0.907, 1.017]** over 13 rows. Headline g was 1.294
[1.212, 1.400] over 11 rows. Above 1, Breenix is slower.

The two numbers are not one instrument's reading. Between g and h the probe went
from version 1 to version 6. Two of h's thirteen OS rows (`process.fork-exec` and
`disk.walk`) were in g's "OS work with unmatched user code" table, and four OS
rows changed their definition. The section "Rows whose instrument changed" names
those rows. Over g's eleven OS rows only, h's ratios have a geomean of 0.949. This
is a point estimate from the rounded row ratios below, with no interval.

## The sitting

- Series: `hl-main-21b1b0ccb-20261209-h2-linux` and
  `hl-main-21b1b0ccb-20261209-h2-breenix`. Both are recorded with
  `vigil-cli breenix bench record`.
- Before: g, `hl-main-b69c97ca2-20261208-g-linux` and `-breenix` (main
  `b69c97ca2`, 21 pairs of 12).
- Built from a detached worktree at `21b1b0ccb` with the stage inputs RIG.md
  names. The kernel, image and four bbench binaries were stamped at that commit.
- `scripts/bench-qemu-arm64.sh run --run hl-main-21b1b0ccb-20261209-h2 --paired --count 21 --round-size 12`
  ran under the `breenix-bench-sitting` deploy lock, from 09:42 to 11:20 ET on
  9 December. No other Breenix workflow ran.
- Sidecar: `probeVersion` 6, `resumeWarmup` 3. The cases without warm-up are
  bobj, bld, bmake, bcc, cargo-noop and network.
- Failed row-samples: Linux 0, Breenix 0. 37 of the 38 reported rows have 21
  rounds; `compile.bcc` has 1, because the rig samples it once, in pair 1.
- Computed with
  `python3 userland/bbench/geomean.py H_LINUX H_BREENIX --before G_LINUX G_BREENIX`
  (10,000 bootstrap draws over rounds, seed 311).

## Table geomeans

| Table | h geomean [95%] | h median | rows | g geomean [95%] | g rows |
| --- | ---: | ---: | ---: | ---: | ---: |
| OS (headline) | 0.973 [0.907, 1.017] | 1.045 | 13 | 1.294 [1.212, 1.400] | 11 |
| OS work with unmatched user code | (no rows) | | 0 | 1.018 [1.007, 1.049] | 2 |
| User-space compute | 1.018 [1.008, 1.024] | 1.008 | 7 | 0.944 [0.925, 0.951] | 7 |
| Toolchain | 0.944 [0.918, 0.955] | 1.065 | 10 | 0.953 [0.940, 0.963] | 10 |
| SSH stack | 0.536 [0.518, 0.546] | 0.767 | 3 | 0.521 [0.514, 0.531] | 3 |
| Phases of OS rows (not distinct measurements) | 1.077 [0.996, 1.157] | 1.069 | 5 | 1.060 [0.984, 1.111] | 5 |

The unmatched table is empty at version 6. From version 2, fork-exec and walk
run the same user code on both guests, so they report in the OS table.

## The OS table, ranked

Each ratio is the rig's paired median, the median of 21 round ratios. "Moved"
means the 95% bootstrap intervals of h and g do not overlap; otherwise the row
reads "no change". The last column says whether the row's instrument changed
between g and h. A move on a row marked "yes" is not credited to the kernel.

| Rank | Row | h ratio [95%] | g ratio [95%] | Since g | Instrument changed |
| ---: | --- | ---: | ---: | --- | --- |
| 1 | `disk.walk-teardown` | 2.595 [2.549, 2.654] | 25.234 [20.387, 29.451] | moved, lower | yes (v2 walker; warm-up) |
| 2 | `disk.small-files-sync` | 1.561 [1.485, 1.784] | 4.477 [4.416, 4.535] | moved, lower | yes (v2 one wall timer; warm-up) |
| 3 | `process.fork-exec` | 1.544 [1.490, 1.597] | 0.791 [0.776, 0.823] (unmatched table) | moved, higher | yes (v2 to v5; warm-up) |
| 4 | `disk.sequential-write` | 1.347 [1.249, 1.455] | 1.362 [1.218, 1.446] | no change | warm-up only |
| 5 | `disk.sequential-read` | 1.194 [0.936, 1.422] | 0.885 [0.816, 1.268] | no change | warm-up only |
| 6 | `memory.driver-map-touch` | 1.113 [0.807, 1.337] | 0.898 [0.746, 1.099] | no change | warm-up only |
| 7 | `network.tcp-guest-to-host` | 1.045 [1.035, 1.050] | 1.041 [1.036, 1.057] | no change | warm-up only |
| 8 | `network.tcp-host-to-guest` | 0.963 [0.942, 0.976] | 0.956 [0.941, 0.968] | no change | warm-up only |
| 9 | `memory.anonymous-touch-descending` | 0.824 [0.777, 0.859] | 1.329 [1.252, 1.466] | moved, lower | warm-up only |
| 10 | `disk.walk` | 0.810 [0.803, 0.823] | 1.309 [1.304, 1.343] (unmatched table) | moved, lower | yes (v2 walker, v6 second sync; warm-up) |
| 11 | `process.getpid` | 0.736 [0.732, 0.738] | 0.759 [0.756, 0.763] | moved, lower | warm-up only |
| 12 | `memory.anonymous-touch` | 0.400 [0.370, 0.410] | 0.437 [0.403, 0.464] | no change | warm-up only |
| 13 | `disk.fsync` | 0.319 [0.297, 0.328] | 0.318 [0.311, 0.328] | no change | warm-up only |

Rows above 1.2 in h: walk-teardown, small-files-sync, fork-exec, sequential-write.

## Rows that moved since g, and what moved them

Pooled medians from each series show which side moved. Each guest has 252
samples per row:

| Row | unit | g Linux | h Linux | g Breenix | h Breenix |
| --- | --- | ---: | ---: | ---: | ---: |
| `disk.walk-teardown` | s | 0.03395 | 0.03332 | 0.8283 | 0.08559 |
| `disk.small-files-sync` | s | 0.08498 | 0.08605 | 0.3824 | 0.1334 |
| `process.fork-exec` | ms per child | 0.1359 | 0.0754 | 0.107 | 0.1155 |
| `memory.anonymous-touch-descending` | s | 0.03675 | 0.03617 | 0.04904 | 0.02969 |
| `disk.walk` | s | 0.001368 | 0.001196 | 0.001785 | 0.0009778 |
| `process.getpid` | ms per 1M | 115.7 | 114.9 | 87.43 | 84.39 |
| `memory.malloc-1t` | ms | 7.48 | 5.663 | 5.839 | 5.784 |
| `memory.malloc-4t` | ms | 7.672 | 5.879 | 6.589 | 6.412 |

- **`disk.walk-teardown`, 25.2 to 2.60 (lower).** The Breenix side moved, from
  828 to 86 ms, and Linux stayed flat. The instrument changed: from version 2
  the teardown uses the shared raw `getdents64` walker, where g used each
  guest's own iterator. The kernel changed too, with BreenFS teardown 2, 3 and
  4 (#3649, #3653, #3671), the pipeline and sync work (#3644, #3660, #3661) and
  the walk work (#3637, #3656). This pair cannot separate the two.
- **`disk.small-files-sync`, 4.48 to 1.56 (lower).** Breenix went from 382 to
  133 ms, and Linux stayed flat. The instrument changed: version 1 summed four
  phase timers, while version 2 runs one wall timer from the first create
  through the return from `sync(2)`, with adjacent phases sharing a boundary
  snapshot. BreenFS sync and teardown changes landed in the same span. Not
  credited to the kernel by this comparison.
- **`process.fork-exec`, 0.791 to 1.544 (higher).** Most of the move is on the
  Linux side: from 136 to 75 µs per child, because from version 2 the child is
  the bare `bbench-exit` ELF on both guests, and Linux's child no longer runs
  glibc's start-up. Breenix went from 107 to 116 µs. In the same span the timer
  changed four times: it now runs through the children's reclamation, the
  boundary read is timed when a sample waits, and the wait ends at the last
  settle (versions 2 to 5). The process changes #3654, #3662 and #3674 also
  landed. The g and h numbers measure different things, so this is not a
  regression finding.
- **`disk.walk`, 1.309 to 0.810 (lower).** Both sides moved: Linux from 1.37 to
  1.20 ms, Breenix from 1.79 to 0.98 ms. The instrument changed: the shared
  walker arrived in version 2, and the second untimed fixture `sync(2)` in
  version 6. The BreenFS walk work (#3637, #3656) also landed. Not credited to
  the kernel.
- **`memory.anonymous-touch-descending`, 1.329 to 0.824 (lower).** Breenix went
  from 49.0 to 29.7 ms, and Linux stayed flat. The only instrument change is
  the resume warm-up. It removes at most the first three post-resume samples
  from each round's timed set. h's Breenix median (29.7 ms) lies below g's
  fastest Breenix sample (38.6 ms over 252), so the warm-up cannot produce this
  move. The kernel change in the span is #3670, descending faults. This move is
  credited to the kernel.
- **`process.getpid`, 0.759 to 0.736 (lower).** Breenix went from 87.4 to 84.4
  ms, and Linux went from 115.7 to 114.9 ms. The only instrument change is the
  warm-up. RIG.md measured getpid at 1.00 to 1.01 of its round median at
  position 1, so the warm-up should not move it by 3%. The move is small and
  plausibly the kernel, but this report does not attribute it to a change.

## Rows whose instrument changed between g and h

| Change | Probe version | Rows |
| --- | --- | --- |
| Bare `bbench-exit` child, byte-identical on both guests; the timer covers the children's reclamation (#3646) | 2 | `process.fork-exec` |
| Shared raw `getdents64` walker on both guests (#3646) | 2 | `disk.walk`, `disk.walk-teardown` |
| One wall timer through `sync(2)` in place of four summed phase timers; adjacent phases share a boundary snapshot (#3646) | 2 | `disk.small-files-sync`; phases `disk.create`, `disk.stat`, `disk.unlink` |
| Boundary `/proc/stat` read out of the timer; a Breenix sample ends at the last wait4 when `reclaim_queued` did not move | 3 | `process.fork-exec` |
| A deferred sample's wait polls `/proc/breenix/reclaim` with no sleep, ending at the last settle | 4 | `process.fork-exec` |
| The boundary read is timed in each sample that waits on reclamation, on both guests | 5 | `process.fork-exec` |
| Walk fixture ends with a second untimed `sync(2)` on both guests | 6 | `disk.walk` |
| Three untimed warm-up samples after each QMP resume (#3667) | rig, not probe | 30 of the 38 reported rows; the 8 without it are `compile.bobj`, `compile.bld`, `compile.bmake`, `compile.bcc`, `compile.cargo-noop` and the host-driven network case's `network.scp-upload`, `network.scp-download` and `ssh.round-trip` |

## The other tables' moves

- **User-space compute.** `memory.malloc-1t` went from 0.772 to 1.008 and
  `memory.malloc-4t` from 0.832 to 1.072, both higher. The Linux side moved:
  malloc-1t from 7.48 to 5.66 ms, below g's fastest Linux sample (6.77 ms).
  Breenix stayed flat (5.84 to 5.78 ms). The malloc probe's source did not
  change. The bbench binary did, because `bu-sys` gained a `bench` feature that
  links libbreenix (#3646), and the warm-up was added. These rows time each
  libc's malloc (glibc against libbreenix-libc), and this report does not
  explain Linux's faster malloc. Not a Breenix change.
- **Toolchain.** `compile.hello-object` went from 1.166 to 1.079, `compile.cargo-noop`
  from 0.770 to 0.732 and `compile.yes-release` from 0.363 to 0.333: 3 of 3 lower.
  `compile.bcc` reads "moved" from 0.863 to 1.045, but it is one sample on
  each side, and its interval is that single sample, so this is not a move.
- **Phases.** `memory.driver-mmap` went from 1.482 to 1.305 (lower). `disk.create`
  went from 1.227 to 1.262 (higher), and its timer boundaries changed in
  version 2.
- **SSH stack.** No change.

## Host load at each pair's start

The rig waits for a 1-minute load at or below 9 before it boots each guest, and
both boots started at or below it: Linux at 7.69, Breenix at 7.12. It does not
check the load between pairs. The loads below were read from
`sysctl -n vm.loadavg` as each round started (1, 5 and 15 minutes; times in ET).

| Pair | Lead | Pair start | Load at pair start | Load at second round's start |
| ---: | --- | --- | --- | --- |
| 1 | Linux | 09:42:27 | 7.12 8.25 7.41 | 7.32 7.54 7.23 |
| 2 | Breenix | 09:47:24 | 8.20 8.09 7.51 | 7.42 8.11 7.62 |
| 3 | Linux | 09:52:05 | 7.31 7.49 7.43 | 5.64 6.70 7.11 |
| 4 | Breenix | 09:56:41 | 7.40 6.96 7.14 | 5.18 6.34 6.88 |
| 5 | Linux | 10:01:17 | 5.92 6.19 6.72 | 9.33 7.48 7.15 |
| 6 | Breenix | 10:06:04 | 8.68 8.24 7.52 | 6.39 7.53 7.33 |
| 7 | Linux | 10:10:40 | 6.37 7.03 7.15 | 5.96 6.82 7.05 |
| 8 | Breenix | 10:15:13 | 4.45 6.00 6.69 | 6.25 6.16 6.66 |
| 9 | Linux | 10:19:49 | 5.13 6.03 6.54 | 5.96 6.09 6.48 |
| 10 | Breenix | 10:24:33 | 8.92 7.03 6.78 | 8.59 7.58 7.04 |
| 11 | Linux | 10:29:31 | 4.79 6.51 6.70 | 6.37 6.33 6.58 |
| 12 | Breenix | 10:34:12 | **10.34** 7.76 7.11 | **9.71** 8.52 7.51 |
| 13 | Linux | 10:39:02 | 7.92 8.10 7.50 | 7.23 7.62 7.39 |
| 14 | Breenix | 10:43:38 | 8.52 7.93 7.54 | 5.90 7.40 7.39 |
| 15 | Linux | 10:48:00 | 4.50 6.38 6.99 | 6.07 6.10 6.76 |
| 16 | Breenix | 10:52:14 | 6.29 6.08 6.66 | 5.46 5.72 6.43 |
| 17 | Linux | 10:56:40 | 5.03 5.46 6.21 | 7.46 6.17 6.36 |
| 18 | Breenix | 11:01:14 | 7.44 6.68 6.54 | 6.75 6.84 6.63 |
| 19 | Linux | 11:05:46 | 5.20 6.10 6.36 | 6.70 6.22 6.35 |
| 20 | Breenix | 11:10:17 | 6.01 6.28 6.37 | 6.37 6.39 6.40 |
| 21 | Linux | 11:15:04 | 6.50 6.21 6.31 | 7.47 6.43 6.35 |

Pair 12 started at a 1-minute load of 10.34, above the brief's limit of 9. With
round 12 left out, each table's geomean and its interval are:
- OS: 0.971 [0.904, 1.018]
- User-space compute: 1.019 [1.011, 1.024]
- Toolchain: 0.942 [0.917, 0.956]
- SSH stack: 0.536 [0.518, 0.547]
- Phases: 1.072 [0.992, 1.158]

In 5 of 5 tables, the geomean without round 12 is within 0.005 of the 21-round
number.

## Deviations from the brief

- The brief asked for a load check before each pair. The rig checks load only
  before each guest boot, and this lane changes no bench code. So the load at
  each pair's start was recorded instead, and the one pair above 9 was tested
  by leaving it out.
- The first launch, `hl-main-21b1b0ccb-20261209-h`, was stopped before Breenix
  booted or any sample ran, so that the sitting would not be bound to a tool
  timeout. The sitting ran again as `-h2`.
- The brief's general rule of before and after halves, 3 pairs, does not apply
  to a headline. As in g, h is one 21-pair sitting on main, and g's recorded
  series is the before.
