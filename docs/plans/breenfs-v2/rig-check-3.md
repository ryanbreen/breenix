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

## Build note

RIG.md's K7 stage (`breenix-e25/ak7-gnuhash-20261130/stage`) was gone from the host's cache when
the halves were built (its parent directory was emptied at 04:30 ET), so both halves used a clone
of the copy headline d (hl-main-71da810d7-20261208-d) keeps with its task; its Cargo's SHA-256 is
the one `toolchain/rust-host/k7/aarch64.json` pins (`33455a6c...`). The K5 input is headline c's
PGO directory, as in rig check 2, and its digests are checked against the K5 record by the build.

## Sitting a (08:24-08:27 ET): results

One hold of `breenix-bench-sitting`, started at a 1-minute load of 5.28 (5.17 when the after half
ended). Series `bfs2-rc3-base-71da810-20261208-a` (before, origin/main 71da810d7) and
`bfs2-rc3-head-f92b41b-20261208-a` (after, f92b41bad: fixes 1 and 2), each recorded with
`vigil-cli breenix bench record`. 3 pairs, round size 8, 24 matched samples per row and half.

| Row | Before: paired median [95%] | After: paired median [95%] | Verdict |
|---|---|---|---|
| disk.create | 2.200 [1.396, 3.154] | 2.150 [1.340, 2.679] | no change (intervals overlap) |
| disk.unlink | 1.426 [1.261, 2.101] | 0.991 [0.771, 1.059] | moved, down (intervals separate) |
| disk.stat | 1.309 [1.230, 1.367] | 1.215 [1.182, 1.295] | no change (intervals overlap) |
| disk.fsync | 0.163 [0.136, 0.393] | 0.199 [0.170, 0.423] | no change (intervals overlap) |

Breenix medians over the 24 samples, before and after: create 6.30 and 7.59 us per file, unlink
3.83 and 2.75 us, stat 0.721 and 0.690 us, fsync 0.0937 and 0.1335 ms. Linux's: create 4.04 and
4.06 us, unlink 2.72 and 2.73 us, stat 0.557 and 0.561 us, fsync 0.545 and 0.516 ms.

Per sample, both halves' creates fall into a fast mode (before 5.35-6.42 us in 13 of 24 samples;
after 5.12-6.75 us in 11 of 24) and a slow mode (before 7.50-13.28 us in 9; after 7.45-12.55 us
in 11), with 2 samples of 24-34 us in each half. The after half has more samples in its slow
mode, which is why its pooled Breenix median is higher while its paired median is not. Unlinks run
3.26-4.12 us in 18 of the before half's 24 samples and 2.00-2.92 us in 19 of the after half's 24.

### Prediction errors

| Row | Predicted factor (range) | Rig factor (after over before) | Predicted verdict | Rig verdict |
|---|---|---|---|---|
| disk.create | 0.83 (0.83-0.95) | 0.977 | no change | no change |
| disk.unlink | 0.72 (0.70-0.78) | 0.695 | moved, down | moved, down; factor 1% below the range |
| disk.stat | 0.93 (0.93-1.0) | 0.928 | no change | no change |
| disk.fsync | 1.00 | 1.22 | no change | no change |

The 4 verdicts match the predictions. Unlink's after half reads 0.99x Linux, inside DEV-305's 1.2x
target; create, at 2.15x, is not. What separates create's two modes on the rig is not attributed
here: the simulator shows a matching pair of host modes in both sides (NOTES.md, DEV-305 round),
and its within-mode create factor (0.88-0.97) is what the rig's paired median shows.

## Decision (DEV-305(4))

Unlink moved down and no row moved up, so fixes 1 and 2, with the attribution spans and the
simulator's bookkeeping fix, go to main in a ready PR from `fs/breenfs-front-2-20261208`.
