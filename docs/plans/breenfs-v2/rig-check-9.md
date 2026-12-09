# BreenFS v2 rig check 9 (DEV-312(3))

Rig check 8 left the commit worker's serial device phase as the sequential stream's largest
cost: per GiB the worker drained for 104-154 ms and prepared for 61-67 ms with the device idle,
then wrote for 147-368 ms with the CPU idle (`write_cached`, one call's chains on the device at
a time). This round overlaps the two: the drain starts each data run's write as soon as the run
is placed, a stream keeps up to 8 chains (4 MiB) on the device, and `write_cached` waits for
them once, before the data FLUSH. The ordering argument and the build are in `NOTES.md`
("DEV-312(3) round").

## Simulator A/B

Sequential profile with direct staging, on the calibrated root image, 3 alternating pairs of
main bc5ec8f74 and the head (one 1 GiB sample each):

| span | main | head |
|---|---|---|
| row, s per GiB | 0.561, 0.552, 0.572 | 0.379, 0.387, 0.387 |
| commit publication, ms per GiB | 519 | 339 |
| write wait, ms | 240 | 93 |
| final fsync wait, ms | 90 | 54 |

Crash corpus (`crash --set full`) at the head with started writes on: 11113 checks, 0 failed.

## Paired sitting: prediction (written before the sitting)

One hold of the lock: origin/main bc5ec8f74 (before, detached worktree) and the head (after,
detached worktree), each a paired run with its own Linux guest, cases sequential, fsync and
small-files, round size 8. The brief asks for 6 pairs; `--count 6` gives each row 6 round ratios.

- disk.sequential-write: moves down. The simulator takes about a third off the row (0.56 to
  0.38 s per GiB) by hiding the device phase behind the drain; on the rig the device phase is a
  larger share of the worker's time (147-368 of a 336-584 ms publication per GiB in rig
  check 8), so the Breenix side should fall by at least a fifth. Expected after median below 1.0, with its
  interval clear of the before interval (rig check 8's before: 1.179 [1.114, 1.350]).
- disk.sequential-read: no change. Reads take no checkpoint path.
- disk.fsync: no change. The fsync rows' data stays under the journal's 2 MiB out-of-line limit,
  so fsync takes the journal path, which this round leaves as it was; the stream holds at most 8
  of the driver's 16 chain slots, so a journal write still finds slots.
- disk.create: no change. Creates run in the foreground against the in-memory namespace; their
  checkpoints write small runs, which now start during the drain instead of after it.
- No row moves up.

If sequential-write moves down and no row moves up, the delivery is a ready PR; otherwise a
draft with these measurements.
