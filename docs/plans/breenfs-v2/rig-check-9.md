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

The host tests then found two defects in that first build, fixed before the sitting (NOTES.md,
"The change" and "How it is built"): short runs started one by one lost `write_cached`'s join
(64 requests where main makes 5), and a device without started writes lost its windowed write
calls. After the fixes, the crash corpus again gave 11113 checks, 0 failed. One sequential pair
gave 0.563 (main) and 0.381 (head) s per GiB. Three small-files pairs gave creates of 5.68,
5.81 and 6.40 us (main) and 5.77, 6.03 and 5.82 us (head), with no commit inside the timed window.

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

## Paired sitting: results

Sitting a, 00:12-00:16 ET on 9 Dec, start load 5.69 (one hold of the lock, after another lane's
headline run). Before: origin/main bc5ec8f74, run `bfs2-rc9-base-bc5ec8f-20261208-a`. After:
8ba20f276, run `bfs2-rc9-head-8ba20f2-20261208-a`. Each half is one paired run with its own Linux
guest, 6 pairs, round size 8, 48 matched samples per row; both halves' series are recorded with
`vigil-cli breenix bench record`. Rig paired medians (Breenix over Linux, times) with their 95%
bootstrap intervals:

| row | before | after | verdict |
|---|---|---|---|
| disk.sequential-write | 1.096 [1.054, 1.136] | 0.984 [0.948, 1.050] | moved down |
| disk.sequential-read | 1.010 [0.959, 1.048] | 0.926 [0.910, 0.973] | no change |
| disk.fsync | 0.258 [0.185, 0.298] | 0.286 [0.132, 0.309] | no change |
| disk.create | 1.264 [1.229, 1.290] | 1.184 [1.163, 1.242] | no change |

Prediction against result: sequential-write moved down, with its after median below 1.0 and the
intervals apart by 0.004 (1.050 against 1.054); sequential-read, fsync and create held (no
change); no row moved up. The size missed: the Breenix side's median went from 0.388 to 0.353 s
(about 9%) against the predicted fifth or more, while the Linux side's went from 0.351 to 0.353
s. This sitting does not attribute the gap between the simulator's third and the rig's 9%.
The create prediction's reason was written before the short-run fix above: runs shorter than
64 KiB, the small-files case's 4 KiB files, still go through `write_cached`'s join, so its
checkpoints write as main does.

## Outcome

sequential-write moved down and no row moved up, so this round is a ready PR.
