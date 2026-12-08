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
