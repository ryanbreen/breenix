# BreenFS v2 rig check 1 (DEV-297(4))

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

## Rig results

Not yet measured.
