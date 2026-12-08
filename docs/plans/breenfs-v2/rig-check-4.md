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
