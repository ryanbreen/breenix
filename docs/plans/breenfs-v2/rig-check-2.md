# BreenFS v2 rig check 2 (DEV-304(4))

The first rig measurement of the front end (design 7.1, 7.2) with the checkpoint's replay
off the foreground's lock (design 6.1). DEV-304(4) withdrew the "summed pieces at or below
6 us" gate: the simulator's full-scale predictions are written first, then the rig decides.

The front end is off in a kernel built from this branch by default. The test build sets
`BREENIX_BREENFS_FRONT=1` at kernel build time (kernel/build.rs sets `cfg(breenfs_front)`, and
boot mounts then set `front::FEATURE`), so the bench volume, the BreenFS root, mounts with the
front end. The rig's root images are journalled (breenfs-mkfs makes the journal by default),
which the front end needs.

## Method

- One sitting under the `breenix-bench-sitting` deploy lock, on the ARM64 QEMU rig
  (`userland/bbench/RIG.md`), started at a 1-minute load at or below 9.
- Before: origin/main in a detached worktree. After: this branch's head in a detached
  worktree, built with `BREENIX_BREENFS_FRONT=1`. Both built with `build-breenix` and the
  stage inputs RIG.md names (`ak5-gnuhash-20261130`, `ak7-gnuhash-20261130/stage`).
- Each half is one paired run with its own Linux guest: `--paired --count 3 --round-size 8
  --cases fsync,small-files,walk`.
- Rows: disk.create, disk.unlink and disk.stat (case `small-files`), disk.fsync (case
  `fsync`), disk.walk (case `walk`). Each half reports the rig's paired median (Breenix over
  Linux per round, the median over the 3 rounds) and a 95% two-level bootstrap interval over
  rounds and matched samples. A row moved only if the two halves' intervals do not overlap;
  otherwise it is "no change".
- Each series is recorded with `vigil-cli breenix bench record`.

Deviation: RIG.md's stage inputs (`ak5-gnuhash-20261130`) no longer match main's K5 record, which pins
the PGO hosted toolchain (bb2e2e61b), so both halves were built exactly as the headline of record
(hl-main-6070a2b14-20261207-c) was: its K5 PGO directory, the verified PGO launcher and driver
reused, `rust-fork-e6` and the E6 toolchain (DEV-304(7) names the stale RIG.md entry).

## Predictions (written before the sitting, 21:50 ET)

The simulator, run the way the rig runs a half: `breenfs-sim sitting --cases
fsync,small-files,walk --rounds 3 --round-size 8`, one mount, on a clone of the before half's
own rig root image (journalled). The simulator was built at origin/main (a0e9ae9c6, journal on)
and at this head (8a7d0a466, journal and front end on), and the two were run in 3 alternating
pairs at a host load of 9.6-13.4. The values are medians of 72 samples per side (3 sittings of 24),
in per-operation units.

| Row | Sim main | Sim head | Factor | Rig main (hl-main-6070a2b14-c, Breenix median) |
|---|---|---|---|---|
| disk.create | 28.46 us | 10.56 us | 0.371 | 30.26 us (sim -6%) |
| disk.unlink | 21.40 us | 5.96 us | 0.279 | 20.57 us (sim +4%) |
| disk.stat | 0.919 us | 1.348 us | 1.465 | 0.847 us (sim +8%) |
| disk.fsync | 0.1033 ms | 0.1038 ms | 1.005 | 0.1185 ms (sim -13%) |
| disk.walk | 1.823 ms | 2.388 ms | 1.310 | 3.439 ms (sim -47%) |

Per-sitting medians, main then head: create 29.8, 23.7, 29.2 against 11.7, 10.0, 10.7 us; unlink
21.7, 17.6, 21.6 against 6.0, 5.2, 6.0 us; stat 0.92, 0.92, 0.92 against 1.44, 1.27, 1.36 us;
walk 1.80, 1.67, 1.94 against 2.56, 2.03, 2.56 ms. Main's creates wait 43-52 ms per sample for
a checkpoint (3 commits per sample), the head's 2-5 ms (1-2 commits), which matches the rig's
slow mode on main (design 6.1).

Predictions. The Linux guest cancels in a factor, so the after half's paired median is predicted
as the before half's times the factor. The range's other end is the additive correction (after =
rig main's Breenix value minus the simulator's difference), which differs where the simulator
misses the rig's absolute value.

| Row | Predicted factor (range) | Predicted Breenix value after | Predicted verdict |
|---|---|---|---|
| disk.create | 0.37 (0.37-0.41) | 11.2-12.4 us | moved, down |
| disk.unlink | 0.28 (0.25-0.28) | 5.2-5.7 us | moved, down |
| disk.stat | 1.47 (1.47-1.51) | 1.24-1.28 us | moved, up |
| disk.fsync | 1.00 | 0.119 ms | no change |
| disk.walk | 1.31 (1.16-1.31) | 3.99-4.51 ms | moved, up at 1.31; at 1.16 it may not separate |

If stat or walk moves up on the rig, DEV-304(4)'s condition for carving ("no row moves up") is
not met. The simulator's head walk rises within a round (2.2 to 3.1 ms over head sitting 1's first
16 samples) and its stat is 0.43 us higher per call; neither cause is attributed yet.

## Sitting a (21:58-22:06 ET): the after half lost its guest

The before half (`bfs2-rc2-base-a0e9ae9-20261207-a`, recorded) completed. The after half's Breenix
guest stopped answering SSH at its first sample (fsync-1), and the rig aborted the paired sitting.
Its serial shows a data abort in the `breenfs-commit` kthread 2.6 s after boot: ESR 0x96000047
at FAR = SP = the thread's stack top less 0x21000, the guard page below its 128 KiB stack, with
the link register in `BreenFs::materialized`. The kernel's heartbeats continued for 390 s after
it; the first sample's SSH session ended with exit 255, and what it waited on was not traced.

Cause (code first): `tests/arm64_breenfs_boot_stack_test.py`, the repository's static budget for
this worker, fails on the head's kernel (publication freeze: 166,128 of 131,072 bytes) and passes
on main's (92,960). The heaviest chain is `commit_due` -> `finish_publication` (20,032) ->
`write_and_install` (35,808) -> `replay_off_lock` (40,464) -> `materialized` (34,672) -> the
replay below it. DEV-303's off-lock replay (design 6.1) runs from the tail of `write_and_install`,
so its frames stacked on the publication's, and that round did not run the budget. The chain
does not go through the front end's switch: a front-end-off build of this branch has the same
functions. The simulator and host tests run on host threads with stacks of a megabyte or more and
cannot see it.

Fix: the worker replays after `finish_publication` returns (in `commit_generation_attempt`), and
`replay_off_lock` keeps its copy and segments in an out-of-line `replay_rounds`, so the swap's
`materialized` runs in a sibling frame. The before half's paired medians (create 5.301 [3.211,
5.404], unlink 5.658 [5.455, 6.264], stat 1.190 [1.121, 1.295], fsync 0.214 [0.122, 0.269], walk
1.911 [1.823, 2.362]) are kept for the record; sitting b repeats both halves.

## Predictions for sitting b (written 22:24 ET, before it)

Sitting b measures a new pair: origin/main 4ab9c4c54 (merged into the branch at dd580df17:
#3614's sequential-write calibration, #3617, the CRC loop) against dd580df17, which carries the
stack fix (f315ca2a9) and is built with `BREENIX_BREENFS_FRONT=1`. Its kernel passes the three
worker budgets (off-lock replay 34,624 bytes free, publication freeze 38,144, preparation
35,728). The simulator was rebuilt at both commits and run as before (3 alternating pairs, 72
samples per side, load 6.7-12.5), on a clone of 4ab9c4c54's rig root image.

| Row | Sim main | Sim head | Factor | Rig main (sitting a's before half, Breenix median) |
|---|---|---|---|---|
| disk.create | 27.34 us | 9.63 us | 0.352 | 20.83 us (sim +31%) |
| disk.unlink | 16.78 us | 5.08 us | 0.303 | 14.71 us (sim +14%) |
| disk.stat | 1.233 us | 1.206 us | 0.978 | 0.642 us (sim +92%) |
| disk.fsync | 0.1033 ms | 0.1037 ms | 1.004 | 0.0900 ms (sim +15%) |
| disk.walk | 1.580 ms | 1.983 ms | 1.255 | 2.329 ms (sim -32%) |

Main's stat is bimodal across sittings in the simulator (0.80, 1.25, 1.28 us); the head's is not
(1.18, 1.22, 1.28 us). The first prediction set's stat rise (1.47) came from main sittings in the low mode (3 of 3: 0.92, 0.92,
0.92 us).

| Row | Predicted factor (range) | Predicted Breenix value after | Predicted verdict |
|---|---|---|---|
| disk.create | 0.35 (0.15-0.35) | 3.1-7.3 us | moved, down |
| disk.unlink | 0.30 (0.20-0.30) | 3.0-4.5 us | moved, down |
| disk.stat | 0.98 (0.94-1.51 over the per-sitting pairs) | 0.61-0.97 us | no change |
| disk.fsync | 1.00 | 0.090 ms | no change |
| disk.walk | 1.26 (1.17-1.26) | 2.73-2.92 ms | up at 1.26; at 1.17 inside sitting a's interval width (+/-13%), so it may not separate |

The range's other end is again the additive correction (rig main's Breenix value less the
simulator's difference). For create and unlink it is the lower end here, because the simulator's
main is above the rig's.

## Sitting b (22:25-22:27 ET): results

One hold of `breenix-bench-sitting`, started at a 1-minute load of 8.84 (8.44 when it ended). Series
`bfs2-rc2-base-4ab9c4c-20261207-b` (before, origin/main 4ab9c4c54) and
`bfs2-rc2-head-dd580df-20261207-b` (after, dd580df17 with the front end), each recorded with
`vigil-cli breenix bench record`. 3 pairs, round size 8, 24 matched samples per row and half. The
after half's serial has the front end's boot line and no fault.

| Row | Before: paired median [95%] | After: paired median [95%] | Verdict |
|---|---|---|---|
| disk.create | 5.493 [4.416, 5.884] | 2.526 [1.533, 2.814] | moved, down (intervals separate) |
| disk.unlink | 5.316 [5.199, 5.613] | 1.408 [1.257, 1.503] | moved, down (intervals separate) |
| disk.stat | 1.211 [1.153, 1.334] | 1.336 [1.176, 1.391] | no change (intervals overlap) |
| disk.fsync | 0.235 [0.168, 0.326] | 0.243 [0.155, 0.314] | no change (intervals overlap) |
| disk.walk | 2.402 [2.039, 2.561] | 2.082 [1.755, 2.251] | no change (intervals overlap) |

Breenix medians over the 24 samples, before and after: create 22.61 and 10.45 us per file; unlink
14.93 and 3.98 us; stat 0.690 and 0.751 us; fsync 0.0933 and 0.1005 ms; walk 2.792 and 2.621 ms.
Linux's medians in the two halves: create 4.08 and 4.28 us, unlink 2.77 and 2.86 us, stat 0.565
and 0.580 us, fsync 0.484 and 0.525 ms, walk 1.226 and 1.354 ms.

Per sample, the after half's creates run 5.7-39.3 us per file (6 of 24 under 8 us, 1 over 20 us),
against 12.5-25.7 us before; its unlinks run 3.4-4.6 us in 21 of 24 samples and 15.6-16.9 us in
3, against 13.8-23.7 us before.

### Prediction errors

The factor is the after half's paired median over the before half's; the error is (predicted -
rig) / rig.

| Row | Predicted factor (range) | Rig factor | Factor error | Predicted value (range) | Rig value | Verdict |
|---|---|---|---|---|---|---|
| disk.create | 0.352 (0.15-0.35) | 0.460 | -24% | 7.3 us (3.1-7.3) | 10.45 us | predicted ("moved, down"); point low |
| disk.unlink | 0.303 (0.20-0.30) | 0.265 | +14% | 4.5 us (3.0-4.5) | 3.98 us | predicted; value inside the range |
| disk.stat | 0.978 (0.94-1.51) | 1.103 | -11% | 0.63 us (0.61-0.97) | 0.751 us | predicted ("no change") |
| disk.fsync | 1.004 | 1.031 | -3% | 0.090 ms | 0.1005 ms | predicted ("no change") |
| disk.walk | 1.255 (1.17-1.26) | 0.867 | +45% | 2.92 ms (2.73-2.92) | 2.621 ms | not predicted: the rig shows no change, point down |

### What the errors say

- **create.** The direction and the verdict were right; the rig's after value (10.45 us) is
  above the predicted range (3.1-7.3 us). The after half's samples spread over two modes and a
  tail: 5.7-7.5 us in 6 samples, 8.3-13.1 us in 16, and 18.4 and 39.3 us; what separates the
  modes on the rig is not attributed here. The simulator's main is 21% above this half's rig
  main and its head 8% under the rig's head, so its saving per create (17.7 us) is larger than
  the rig's (12.2 us).
- **unlink.** Inside the predicted range. The 3 slow samples (15.6-16.9 us) match the
  simulator's mode B, a deferred list at FRONT_MAX while a commit is in flight.
- **stat.** No change, as predicted for this pair. The first prediction set (1.47, for the pair
  of sitting a) would have been wrong: its main sittings were in the simulator's low stat mode.
- **walk.** The simulator predicted a rise of 17-26% and the rig shows no change. Breenix's walk
  fell 6% (2.792 to 2.621 ms) while Linux's rose 10% between the halves. The simulator's walk is
  32% under the rig's on main, and DEV-304(3)'s walk attribution (profile inside a full headline
  round) is still open, so the simulator's walk is not a quotable predictor yet.

## Decision (DEV-304(4))

Create and unlink moved down and no row moved up, so the front end is carved into its own PR to
main, on by default (branch `fs/breenfs-front-20261207`), with the checkpoint's off-lock replay,
cancellation and the worker stack fix.
