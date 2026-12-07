# BreenFS v2 rig check 1 (DEV-297(4))

A record of the draft (#3594) at the time. On main the journal is on by default and the
build-time switch described below does not exist (DEV-299(3a)).

The first rig measurement of the M1 journal. It is a test build only and is not merged as a
behaviour: the kernel is built with `BREENIX_BREENFS_JOURNAL=1` (kernel/build.rs sets
`cfg(breenfs_journal)`, and boot mounts then set `journal_apply::FEATURE`), so the bench
volume, which is the BreenFS root, mounts with the journal. A kernel built without the
variable (main's, and this branch's by default) does not set the feature.

## Method

- One sitting under the `breenix-bench-sitting` deploy lock, on the ARM64 QEMU rig
  (`userland/bbench/RIG.md`).
- Before: origin/main (1bc381897) in a detached worktree, built with `build-breenix` and RIG.md's
  stage inputs. After: this branch's head, built the same way with `BREENIX_BREENFS_JOURNAL=1`.
- Each half is one paired run with its own Linux guest: `--paired --count 3 --cases
  fsync,small-files,sequential` at the default round size of 8.
- The rows are disk.fsync (case `fsync`), disk.create (case `small-files`) and
  disk.sequential-write (case `sequential`). Each half reports the rig's paired median
  (Breenix over Linux per round, the median over the 3 rounds) and its 95% bootstrap
  interval from `scripts/bench-qemu-arm64.sh ratios`. A row moved only if the two halves'
  intervals do not overlap; otherwise it is "no change".
- The same sitting takes `scripts/bench-qemu-arm64.sh profile` for the M2 calibration
  constants (design 9.3, DEV-296(2)(c)).

## Predictions (written before the sitting)

The simulator's full run at this branch's code (iteration 19 in `iterations.md`), feature
off against feature on, on the same tree. The Linux guest is the same in both halves, so a
prediction is stated as the factor by which the after half's paired median should differ
from the before half's, plus the Breenix value in the simulator's units against the
calibration rig value for main (design 9.1, `tools/breenfs-sim/calibration.json`).

| Row | Sim off | Sim on | Predicted factor (after / before paired median) | Predicted Breenix value after | Predicted verdict |
|---|---|---|---|---|---|
| disk.fsync | 0.560 ms | 0.103 ms | 0.39 (range 0.18-0.43) | 0.29 ms (range 0.14-0.32) | moved, down |
| disk.create | 16.47 us | 17.49 us | 1.06 (range 1.01-1.06) | 15.8 us | no change |
| disk.sequential-write | 0.738 s/GiB | 0.801 s/GiB | 1.09 (range 1.06-1.09) | 0.69 s/GiB | no change |

How each prediction was made:

- **fsync.** Design 9.1's additive correction is the point: the simulator misses about
  0.18 ms of guest work per fsync that the journal does not remove, so after = rig before -
  (0.560 - 0.103) ms. On main's calibration value (0.745 ms) that is 0.288 ms, a factor of
  0.39. The multiplicative correction (0.745 x 0.103 / 0.560 = 0.137 ms, factor 0.18) is the
  low end. The device-model correction (+0.033 ms, 0.321 ms, factor 0.43) is the high end.
- **create.** This run's +6.2%. Iteration 11's alternating `quick` runs put the record
  encoding at about +1%, and the low end of the range uses that. Either way the change is
  smaller than three pairs can separate, so the predicted verdict is "no change".
- **sequential-write.** This run's +8.5%. Iteration 6 traced it to the reap shift: the first
  checkpoint after a journal-served fsync row reaps the earlier cases' orphans inside the
  sequential write. On the rig, sequential also follows fsync and small-files in each round,
  so the same shift is expected. Iteration 11 measured +6%, the low end. The predicted
  verdict is "no change" for the same reason as create.

Each prediction gets two errors. The factor error is (predicted factor - rig factor) / rig
factor, where the rig factor is the after half's paired median divided by the before half's
(the Linux guest cancels). The value error is (predicted value - rig value) / rig value, where
the rig value is the after half's Breenix median in the simulator's units.

### Addendum to the predictions (written at 17:50 ET; the sitting started at 18:38 ET)

The rig's Breenix median pools all of a boot's samples, so the before half includes the
within-boot aging that design 9.2 traced (journal off, the simulator's fsync rises from 0.551
ms in round 1 to a median of 0.749 ms over 21 rounds; the rig's own pooled fsync in
hl-buddy-20261206-a was 1.07 ms against the 0.745 ms fresh value calibration.json uses). The
journal's fsync does not age (0.103 ms in 21 of 21 rounds). Medians over the 21 aging rounds,
off and on: fsync 0.749 and 0.103 ms; create 15.59 and 17.43 us (+11.8%); sequential-write
0.732 and 0.818 s/GiB (+11.7%). The aging rounds are single samples, so they are noisier
than the 5-sample fresh rows used above.

Revised predictions, which replace the factor column above where they differ:

| Row | Predicted factor | Predicted Breenix value after | Predicted verdict |
|---|---|---|---|
| disk.fsync | 0.28 (range 0.14-0.32) | 0.29 ms (range 0.14-0.32), unchanged | moved, down |
| disk.create | 1.06 (range 1.01-1.12) | 15.8 us, unchanged | no change |
| disk.sequential-write | 1.09 (range 1.06-1.12) | 0.69 s/GiB, unchanged | no change |

The fsync factor is the unchanged value prediction (0.29 ms) over an aged before value of
0.745 x 0.749 / 0.551 = 1.01 ms; its low end is the simulator's aged ratio, 0.103 / 0.749,
and its high end is 0.321 / 1.01.

## Rig results

One sitting, 18:38-18:50 ET, under the `breenix-bench-sitting` lock. Each guest started at a
1-minute load at or below 9 (the after half waited about 8 minutes for it). Series:
`bfs2-rc1-base-1bc3818-20261206-a` (before, origin/main 1bc381897) and
`bfs2-rc1-head-221f5a8-20261206-a` (after, 221f5a8b4 with the journal), each recorded with
`vigil-cli breenix bench record`. 3 pairs, round size 8, 24 matched samples per row and half;
intervals are 95% two-level bootstrap intervals over rounds and matched samples.

| Row | Before: paired median [95%] | After: paired median [95%] | Verdict |
|---|---|---|---|
| disk.fsync | 1.205 [0.647, 2.137] | 0.272 [0.162, 0.426] | moved, down (intervals separate) |
| disk.create | 4.451 [3.474, 5.180] | 6.673 [4.900, 8.464] | no change (intervals overlap) |
| disk.sequential-write | 1.600 [1.560, 1.781] | 1.810 [1.670, 1.876] | no change (intervals overlap) |

Breenix medians over the 24 samples, before and after: fsync 0.787 and 0.160 ms; create 19.7 and
27.9 us per file; sequential-write 0.590 and 0.631 s/GiB.

### Prediction errors

| Row | Predicted factor | Rig factor | Factor error | Predicted value | Rig value | Value error | Verdict |
|---|---|---|---|---|---|---|---|
| disk.fsync | 0.39 (addendum 0.28) | 0.226 | +73% (addendum +24%) | 0.29 ms | 0.160 ms | +81% | predicted |
| disk.create | 1.06 | 1.499 | -29% | 15.8 us | 27.9 us | -43% | predicted ("no change"), point far off |
| disk.sequential-write | 1.09 | 1.131 | -4% | 0.69 s/GiB | 0.631 s/GiB | +9% | predicted |

The simulator's journal-off medians against the before half's Breenix medians: fsync 0.749
against 0.787 ms (-5%), create 15.6 against 19.7 us (-21%), sequential-write 0.732 against
0.590 s/GiB (+24%).

### What the errors say

- **fsync.** The journal's fsync is 0.160 ms on the rig, inside the predicted range (0.14-0.32
  ms) and close to its low end, the multiplicative correction (0.137 ms). The additive
  correction of design 9.1 was wrong: it assumed about 0.18 ms of guest work per fsync that
  the journal would not remove, and the rig shows that most of it went with the commit. The simulator's fsync on the journal path (0.103 ms) is 36% under the rig, so the
  journal path still has guest-side cost the simulator does not execute (the M2 constants).
  Against the before half's aged value the simulator's main fsync is now within 5%; the
  -24.7% in calibration.json compared the simulator with the rig's fresh value, not its pooled
  median.
- **create.** The fast samples did not move (about 0.145 s per 10,000 files in both halves);
  the slow samples, the ones a checkpoint overlaps, grew from 0.22-0.28 s to 0.32-0.38 s, and
  more samples were slow. The cause is not established. The profiled small-files sample (journal
  kernel) spent 21 ms of its checkpoints in `prepare-reap` and 48 ms in `drain-dirty`, which
  points at checkpoint work the journal-served fsyncs no longer do. A simulator run at the rig's
  fsync count (`BREENFS_SIM_FSYNCS=8000`, iteration 20) does not reproduce it: create +3.6%
  with the journal, on a host loaded enough to inflate both sides' absolute values. Attributing
  the slow mode needs small-files profiles of both halves in one sitting.
- **sequential-write.** Within 4% on the factor. The reap shift of iteration 6 predicted a
  change of about this size; this sitting did not test that cause.

### Profile for the M2 constants (DEV-296(2)(c), design 9.3)

Profiled in the same sitting at 221f5a8b4 with the journal: fsync, small-files, sequential and
getpid, one sample each, with the instrument's overhead included. getpid: 171.7 ns per call,
of which about 110 ns is kernel time; the entry and exit path (syscall entry, dispatch, the
IRQs-masked return path) is about 80% of that, and `preempt_disable` alone is 14.7% of kernel
samples, the per-lock and per-preemption bookkeeping the simulator does not execute.
small-files: `breenix_kmem_memcpy` is the top kernel function (13.9%), then B-tree search and
ordered-map lookups. The profiled journal fsync was 0.109 ms. The constants are fitted from this
profile when M2 starts, not in this round.
