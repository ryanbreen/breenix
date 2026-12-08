# BreenFS v2 rig check 4 (DEV-306(3))

The rig measurement of fix 1 (671f52a20): setattr and a regular file's rename go through the
front end, so another process's `fchmod`, `fchown` or state-file rename no longer settles the
whole deferred list under the mount lock while bbench creates files. The attribution that chose
it is in NOTES.md (DEV-306 round). There is no fix 2; NOTES.md records why.

## Method

- One sitting under the `breenix-bench-sitting` deploy lock, on the ARM64 QEMU rig
  (`userland/bbench/RIG.md`). It starts at a 1-minute load at or below 9, with no backup
  running, outside 2:00-2:20 AM ET, and between 11 PM and 6 AM ET only with the podcasts marker
  present.
- Before: origin/main 52a797650 in a detached worktree. After: this branch's head in a detached
  worktree. Both are built the way rig check 3's halves were, with the toolchain inputs RIG.md
  names since #3623 (`~/.local/share/breenix/toolchain`: the K5 PGO build, the K7 stage and the
  E6 toolchain), the K5 compiler, driver and `libc.so` checked against the K5 record's digests.
  Rig check 3's build script also re-verified the #3605 source image by digest; the bench
  cleanup removed that image, so this check's script (rc4 `build_pgo4.py`) leaves that step out.
- Each half is one paired run with its own Linux guest: `--paired --count 3 --round-size 8
  --cases fsync,small-files`.
- Rows: disk.create, disk.unlink and disk.stat (case `small-files`), and disk.fsync (case
  `fsync`). Each half reports the rig's paired median (Breenix over Linux per round, the median
  over the 3 rounds) and a 95% two-level bootstrap interval. A row moved only if the two halves'
  intervals do not overlap; otherwise it is "no change".
- Each series is recorded with `vigil-cli breenix bench record`.

## Predictions (written before the sitting)

The simulator runs no log daemon, so it cannot show this fix's effect; the predictions come from
the rig's own attribution. In the profile sitting at main (24 samples), the 8 samples with no
foreign settle in their create phase ran 6.0-7.0 us per create (profile kernel), and rig check 3's
fast mode was 5.1-6.8 us per create (release kernel) against Linux's 4.0-4.2 us.

- **disk.create.** With the settles gone, the after half's creates are predicted in the fast mode
  in at least 20 of 24 samples (the remainder being the checkpoint-overlap tail the simulator
  shows in 2-3 of 24 on main and on the head alike), so its paired median is predicted at
  1.3-1.7 with an interval no wider than 0.5. The before half is predicted like rig check 3's
  halves and the profile sitting: 8-13 of 24 samples fast, paired median 2.0-2.9. Its interval's
  low end follows its fast samples: in rig check 3 it reached 1.34-1.40, below the after half's
  predicted upper end. Predicted verdict: no change unless the before half draws few enough fast
  samples to lift its interval's low end above the after half's high end (fewer than about a
  third fast); the paired median itself is predicted to fall by 0.5 or more.
- **disk.unlink.** The settles that landed in the unlink phase made 4-6 of 24 unlink samples
  10-16 us (profile kernel). Removing them moves values in the tail, not the middle. Predicted:
  paired median within 0.1 of the before half's (rig check 3's head read 0.991), no change.
- **disk.stat.** Stat's path is unchanged and its samples did not split. Predicted: no change.
- **disk.fsync.** The fsync case's path is unchanged. Predicted: no change.

No row is predicted to move up.

## Sitting a (09:52-09:54 ET): results

One hold of `breenix-bench-sitting`, started at a 1-minute load of 8.33 (7.15 when the after half
ended). Series `bfs2-rc4-base-52a7976-20261208-a` (before, origin/main 52a797650) and
`bfs2-rc4-head-fea84c9-20261208-a` (after, fea84c99b: fix 1), each recorded with `vigil-cli
breenix bench record`. 3 pairs, round size 8, 24 matched samples per row and half. The bootstrap
step first failed writing to an output directory the host had removed; it was re-run on the
recorded series after the sitting, with no rig work.

| Row | Before: paired median [95%] | After: paired median [95%] | Verdict |
|---|---|---|---|
| disk.create | 2.575 [1.643, 2.991] | 1.383 [1.328, 2.941] | no change (intervals overlap) |
| disk.unlink | 0.970 [0.800, 1.037] | 0.837 [0.803, 1.812] | no change (intervals overlap) |
| disk.stat | 1.246 [1.169, 1.305] | 1.248 [1.200, 1.282] | no change (intervals overlap) |
| disk.fsync | 0.226 [0.132, 0.303] | 0.156 [0.142, 0.366] | no change (intervals overlap) |

Breenix medians over the 24 samples, before and after: create 10.35 and 5.87 us per file,
unlink 2.83 and 2.43 us, stat 0.767 and 0.732 us, fsync 0.1305 and 0.1034 ms. Linux's: create
4.35 and 4.22 us, unlink 3.00 and 2.86 us, stat 0.629 and 0.595 us, fsync 0.656 and 0.622 ms.

Per sample (`receipts.py`), the before half's creates are fast (5.55-6.26 us) in 5 of 24
samples and 7.24-16.80 us in the other 19. The after half's are 5.21-6.56 us in 16 of 24,
7.49-8.98 us in 4, and 18.2-27.2 us in 4 (samples 4, 21, 22 and 23), each of the last with 93-677
device writes during the create phase: a checkpoint writing while the creates run, the overlap
tail the simulator shows on main and on the head (NOTES.md, fix 2). Three of the 4 are in the
third round (samples 17-24), so that round's paired ratio is high and the two-level bootstrap's
upper end reaches 2.941.

### Prediction errors

| Row | Predicted | Rig | Predicted verdict | Rig verdict |
|---|---|---|---|---|
| disk.create | after 1.3-1.7, interval at most 0.5 wide; before 2.0-2.9 with 8-13 fast samples; fast mode in at least 20 of 24 after samples | after 1.383, interval 1.61 wide; before 2.575 with 5 fast samples; 16 of 24 fast | no change | no change |
| disk.unlink | within 0.1 of the before half | 0.133 below it | no change | no change |
| disk.stat | no change | 1.246 -> 1.248 | no change | no change |
| disk.fsync | no change | 0.226 -> 0.156 | no change | no change |

The create verdict matches, for a different reason than predicted. The prediction expected the
overlap from the before half's low end; the before half drew 5 fast samples, so its low end
(1.643) is above the after half's paired median. The overlap comes from the after half's high
end: the checkpoint-overlap tail took 4 of its 24 samples instead of the 0-3 predicted, 3 of them
in one round. The paired median fell by 1.19, and the after half's 16 fast samples read 1.23-1.55 times
Linux, against DEV-306's 1.2x target.

## Decision (DEV-306(3))

Create did not move by the rig's rule, so there is no ready PR: fix 1 stays on
`fs/breenfs-v2-20261206` (#3594). What stands between this head and a create that moves is the
checkpoint-overlap tail: a checkpoint that writes a sample's data while its creates run (4 of
24 after samples at 18-27 us). That is the next attribution, on the rig's receipts and the
simulator, which reproduces it.
