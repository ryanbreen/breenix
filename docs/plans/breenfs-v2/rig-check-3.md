# BreenFS v2 rig check 3 (DEV-305(4))

The rig measurement of the front end's first two per-piece fixes on top of main, which carries the
front end since #3618 (71da810d7):

- Fix 1 (5a276ea8e): an `O_CREAT` open without `O_EXCL` probes the path cache for its last
  component and does not ask the filesystem about a missed name.
- Fix 2 (9e6f72750): plain unlink of an absolute path takes its parent from the cached prefix.

The attribution that chose them is in NOTES.md (DEV-305 round) and iterations 114-118.

## Method

- One sitting under the `breenix-bench-sitting` deploy lock, on the ARM64 QEMU rig
  (`userland/bbench/RIG.md`). It starts after headline d releases the rig, at a 1-minute load at
  or below 9, with no backup running, outside 2:00-2:20 AM ET, and between 11 PM and 6 AM ET only
  with the podcasts marker present.
- Before: origin/main 71da810d7 in a detached worktree. After: this branch's head in a detached
  worktree. Both are built with `build-breenix` as rig check 2's halves were, with the K5 PGO
  build that `toolchain/rust-host/k5/aarch64.json` pins (RIG.md, "Inputs"), the
  `ak7-gnuhash-20261130` K7 stage and the E6 toolchain.
- Each half is one paired run with its own Linux guest: `--paired --count 3 --round-size 8
  --cases fsync,small-files`.
- Rows: disk.create, disk.unlink and disk.stat (case `small-files`), and disk.fsync (case
  `fsync`). Each half reports the rig's paired median (Breenix over Linux per round, the median
  over the 3 rounds) and a 95% two-level bootstrap interval over rounds and matched samples. A
  row moved only if the two halves' intervals do not overlap; otherwise it is "no change".
- Each series is recorded with `vigil-cli breenix bench record`.

## Predictions (written 07:35 ET, before the sitting)

The simulator, run the way the rig runs a half: `breenfs-sim sitting --cases fsync,small-files
--rounds 3 --round-size 8`, one mount, on a clone of a journalled rig root image (4ab9c4c54's).
Base is d76381108, main's code with the simulator's bookkeeping fix (iteration 115) and the
profile-only spans; head is 9e6f72750. 4 alternating pairs at a host load of 6.7-8.9, 96 samples
per side, per-operation units.

| Row | Sim main | Sim head | Factor (pooled) |
|---|---|---|---|
| disk.create | 9.641 us | 8.024 us | 0.832 |
| disk.unlink | 5.277 us | 3.778 us | 0.716 |
| disk.stat | 0.879 us | 0.820 us | 0.932 |
| disk.fsync | 103.8 us | 103.5 us | 0.997 |

The sittings fall into two host modes that both sides show. Stat moves with the mode, and these
commits do not change stat's path. In the slow mode, stat is 0.88-0.94 us; main's creates are
9.7-10.8 us against the head's 8.8-9.2 us, and its unlinks 5.2-5.8 us against 4.2-4.3 us. In the
fast mode, stat is 0.67-0.71 us; main's create and unlink are 6.2 and 3.8 us, the head's 5.6-6.0
and 2.7-2.8 us. Within a mode the factors are 0.88-0.97 for create and 0.70-0.78 for unlink. A
first set of 3 pairs, taken at loads of 20-56, gave 0.755 and 0.655. So the predicted range runs
from the pooled factor to the within-mode end.

The before half's paired medians are predicted from main's last paired values: rig check 2's after
half (the same front end, built by its switch) read create 2.526, unlink 1.408, stat 1.336 and
fsync 0.243, and a later paired run at main read create about 2.2-2.5 and unlink about 1.4-1.6.

| Row | Predicted factor (range) | Predicted after paired median | Predicted verdict |
|---|---|---|---|
| disk.create | 0.83 (0.83-0.95) | 1.8-2.4 | no change: rig check 2's after interval for create was 1.3 wide ([1.533, 2.814]), wider than the predicted move |
| disk.unlink | 0.72 (0.70-0.78) | 1.0-1.25 | moved, down: rig check 2's unlink intervals were 0.25-0.41 wide |
| disk.stat | 0.93 (0.93-1.0) | 1.1-1.35 | no change |
| disk.fsync | 1.00 | 0.24 | no change |

Neither row is predicted to reach DEV-305's 1.2x target for create; unlink's predicted range
reaches it at its low end.
