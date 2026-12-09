# BreenFS v2 rig check 8 (DEV-310(4))

Closed PR #3636 ranked a 1 GiB sequential write at main (d0926f0a8, profile kernel, 378 ms with
the final fsync): the writer waiting for checkpoint progress 117.1 ms per GiB (dirty-budget waits
74.7, space waits 42.0), syscall staging and the copy from user 91.7, the final fsync waiting for
publication 59.6, the copy into the cache and page publication 56.2, page preparation and frame
allocation 45.3. disk.sequential-write was 1.348 [1.137, 1.453] in headline f and 0.991
[0.959, 1.047] in #3636's own pairs. This check attributes the writer's wait and the final
fsync's wait, in the simulator and then on the rig, fixes the largest cause, and measures the fix
with 6 pairs.

## Simulator attribution

The simulator's sequential profile (`BREENFS_SIM_SEQUENTIAL_PROFILE=1`, with the direct-map
checkpoint staging of 75bbc5a91, `BREENFS_SIM_CHECKPOINT_DIRECT=1`) at origin/main 00e8d0eaa,
on the calibrated root image, one 1 GiB sample. A scratch copy of the tree (not committed) turns
on the profile kernel's wait sites and freeze reasons for the simulator and adds a timeline line
at each worker phase, each freeze, each install and around each dirty-limit wait.

**What the writer waits for.** 276 ms of write waits in that sample:

- the dirty limit (`write.wait-dirty`): 244 ms in 222 waits. The writer charges each 1 MiB
  write's pages against the limit (dirtyable / 5, 344 MiB here) and parks until an install
  releases a generation's charge;
- space (`write.wait-space`): 32 ms in one wait, at about 140 MiB into the stream. Its refusal
  receipt: free 1,956,458 blocks, open-generation grants 1,931,856, request 27,328 blocks for
  one 1 MiB write;
- journal space, a full front-end list and a busy release view: 0 waits at each of the 3 sites.

**Why one 1 MiB write asks for 27,328 blocks.** The file is created by the front end, so until
the next freeze its writes are priced by `front_data_grant`, which adds each write's EXTENT keys
and SPACE changes to the generation's running bound (design 7.1). It adds the file's whole open
page count (`pages`, the pages the generation already holds for the file) rather than the pages the
write adds (`new_pages`), so the k-th write of a stream adds about 256k keys and the bound grows
with the square of the stream: after about 140 writes the open generation's grants reach the
free space, admission is refused, and the writer waits for a publication
(`reservation_pressure`). After that freeze the file is no longer front-priced, and its later
writes cost 304 blocks each (256 data blocks and 48 of metadata).

**The worker is the bound.** Per generation of about 145 MiB the worker drains the frozen pages
into the tree (21-30 ms: the copy of each page into a run buffer, CRC32C of each block, the copy
of the run into its direct-map staging block, the EXTENT insert), prepares (11-17 ms), writes
(40-50 ms, the device), installs, and makes the installed pages clean (`FrozenPages::adopt`,
about 5 ms) and drops the generation before it can freeze the next one. The writer's own work is
about 0.2 ms per MiB, so it fills the space the limit leaves while each generation publishes and
then parks. Removing the space wait in the simulator (`new_pages` in `front_data_grant`) moves
the stream's first freeze from 140 to 171 MiB, and the wait moves to the dirty limit: write
waits 276 -> 272 ms, the final fsync 54 -> 95 ms, the row 0.556 -> 0.603 s per GiB. So the
space wait is a pricing defect, but not the stream's cost; the stream's cost is the worker's
time per generation.

**Why the final fsync waits for publication.** A 1 GiB file's dirty data is far past the
journal's 2 MiB out-of-line limit, so fsync takes the checkpoint path: it asks for a freeze and
waits for the install of the generation holding the file's last pages, after the one already
publishing. In the simulator's sample those are a 110 MiB and a 33 MiB generation (54 ms).

## Rig attribution: prediction (written before the sitting)

One hold of the lock: the profile-feature kernel of origin/main 00e8d0eaa in profile mode,
case sequential, 4 samples, each profiled and each with `/proc/breenix/fs-mutation-costs` read
before and after it.

- Each sample's write waits are at least 80% `write.wait-dirty` and `write.wait-space`; journal
  space, a full front list and a busy release view are 0.
- Each sample has exactly one `write.wait-space` wait (the `front_data_grant` refusal), 20-60 ms,
  and its freeze reasons count one `reservation_pressure`.
- The worker's per-GiB time is at least 1.5 times the writer's own (non-waiting) write time:
  the stream is bound by the worker.
- Of the worker's phases, `drain-dirty` (the copies and the CRC) takes at least as long as
  `write-cached` (the device).
- The final fsync's wait is 40-90 ms.

## Rig attribution: results

Sitting a, 19:32 ET, 1-minute load 7.85, run `rc8-prof-00e8d0e-20261208-a`, exit 0. Each
sample's `/proc/breenix/fs-mutation-costs` delta (ms for the 1 GiB sample), samples 1-4:

| slot | 1 | 2 | 3 | 4 |
|---|---:|---:|---:|---:|
| write operation | 436.3 | 424.6 | 244.8 | 220.4 |
| write wait | 266.2 | 313.2 | 132.2 | 101.4 |
| write wait-dirty | 245.8 (8) | 293.4 (7) | 113.7 (6) | 82.4 (5) |
| write wait-space | 19.3 (2) | 18.3 (2) | 18.0 (2) | 18.2 (2) |
| commit publication (8 generations) | 584.4 | 555.2 | 358.6 | 335.9 |
| commit drain-dirty | 154.2 | 104.3 | 105.7 | 106.2 |
| commit prepare-files | 66.3 | 62.2 | 66.9 | 60.8 |
| commit write-cached | 348.0 | 367.5 | 164.5 | 147.4 |
| commit device-flush | 7.9 | 78.6 | 53.8 | 25.9 |
| fsync wait | 78.4 | 72.9 | 40.1 | 40.8 |
| block write wait (profile) | 333.3 | 282.6 | 103.5 | 114.2 |

Each sample froze 8 generations: 6 background, 1 `grants_due`, 1 `reservation_pressure`.

Prediction against result:

- Dirty and space waits are at least 80% of the write waits: held, 99.3-99.6% in 4 of 4.
- Exactly one space wait of 20-60 ms: wrong. Each sample has 2 space waits, 18.0-19.3 ms
  together. The first is the `front_data_grant` refusal (request 25,216-27,136 blocks with the
  open generation's grants at 1,649,547-1,907,461 of 1,674,243-1,936,986 free). The second is the
  next write's ordinary 304-block request, refused while the frozen generation still holds the
  bloated grant (`grants_n` 1,649,547-1,907,461). One `reservation_pressure` freeze: held.
- The worker's time is at least 1.5 times the writer's own: held. Publication 336-584 ms
  against the writer's non-waiting time (operation less wait) of 111-170 ms, 2.8-5.0 times.
- `drain-dirty` at least as long as `write-cached`: wrong in 4 of 4. The device phase is
  147-368 ms and varies with the host's block write wait (103-333 ms over the same 1,027 MiB);
  drain-dirty is 104-154 ms.
- The final fsync's wait 40-90 ms: held, 40.1-78.4 ms.

CPU, sample 4 (0.432 s window, 4 CPUs): `breenix_kmem_memcpy` 546 samples at 4000 Hz,
`checksum_four` 397 (both CRC passes: the drain's and preparation's check), `allocate_claimed`
256, `large::deallocate` 206. The commit worker's thread time is 0.231 CPU-s.

**Attribution.** The writer waits for the dirty limit (82-293 ms of its 101-313 ms), and the
dirty limit waits for the commit worker: a generation's charge is released only at its install,
and the worker publishes 8 generations serially at 336-584 ms per GiB, 2.8-5.0 times the
writer's own time. Of the worker's time, the device phase is the largest and the least stable
(147-368 ms); of its CPU, the copies and the two CRC passes are the largest. The space wait
(18-19 ms) is the `front_data_grant` pricing defect. The final fsync waits for publication
because a 1 GiB file's dirty data is past the journal's 2 MiB out-of-line limit, so fsync waits
for the install of the generation holding the file's last pages (40-78 ms).

The device phase's time is the device's: shortening it needs the worker to overlap its device
writes with its CPU work (the drain and preparation of the next runs while the previous runs are
in flight). That is a change of the worker's structure, beyond this brief; it is the next design
decision, recorded here and not taken.

## Fixes

- **Fix 7, stage each checkpoint run once.** The drain copied each frozen page into a run
  buffer, computed the run's CRCs from it, then copied the run into its direct-map staging block.
  `DirtyPages::stage_runs_shared` now hands each run to `Files::write_checkpoint_filled` as a
  fill that copies the frames, under their slot locks, straight into the staging block; the CRCs
  and the device writes read that copy. One copy of each byte and the drain's 1 MiB run buffer
  are gone. A run that is not whole blocks still goes through a buffer.
- **Fix 8, price a front-created file's write for the pages it adds.** `front_data_grant` now
  prices `new_pages` EXTENT keys and SPACE changes, so a stream's k-th write no longer pays for
  k writes' keys and the `reservation_pressure` freeze and both space waits go.

Deviation from the brief: the brief asks for one fix of the largest cause; the largest cause is
the worker's serial device phase, whose fix is structural, so this round lands the two bounded
fixes the attribution found on the worker's and the writer's paths, as two numbered commits.

## Simulator A/B of the fixes

Four alternating pairs of the simulator's sequential sample (direct staging, calibrated image),
main (00e8d0eaa) then the head, niced, at a host 1-minute load of 20-36 from other work. The
simulator times its CPU work on the host, so its spans carry that load. Ranges over the 4
samples of each side, ms:

| span | main | head |
|---|---:|---:|
| commit drain-dirty | 154.3-188.3 | 149.6-167.3 |
| commit prepare-files | 99.4-107.4 | 101.4-110.9 |
| commit write-cached (the device model) | 297.2-297.9 | 297.0-297.5 |
| commit publication | 621.6-657.6 | 614.8-645.3 |
| write wait | 338.8-368.9 | 299.5-320.6 |
| final fsync wait | 49.9-57.9 | 100.2-110.4 |
| row, s per GiB | 0.657-0.716 | 0.685-0.724 |

Fix 7 shortens the drain by about a tenth (medians 168.5 and 156.6 ms). Fix 8 removes the space
waits, and the writer's wait drops by about 40 ms, but the final fsync's wait grows by about
50 ms: without the `reservation_pressure` freeze the generations fall differently against the
end of the stream, and the last one still publishes after the last write. The row does not
move, because the stream is bound by the worker's total publication time and the fixes take
about 2% of it.

## Paired sitting: prediction (written before the sitting)

One hold of the lock: origin/main 00e8d0eaa (before) and the head (after), each a paired run
with its own Linux guest, cases sequential, fsync and small-files, round size 8. The brief asks
for 3 pairs in the rig's paired mode; this sitting takes 6 pairs (`--count 6`), so each row has
6 round ratios.

- disk.sequential-write: no change. Each half's paired median is within 5% of the other's, and
  the intervals overlap: the fixes remove about 2% of the worker's publication time on the
  simulator, inside the rig's sample-to-sample device spread (103-333 ms of block write wait per
  GiB in the attribution sitting).
- disk.sequential-read, disk.fsync and disk.create: no change. Reads do not drain; the fsync
  rows' data stays under the journal's 2 MiB out-of-line limit; a file's first write is priced
  the same before and after fix 8 (`reservation_runs` returns equal `new_pages` and `pages` for it).
- No row moves up.

With sequential-write expected not to move, the expected delivery is a draft PR with the
attribution, per the brief.

## Paired sitting: results

Sitting a, 20:56-21:02 ET, start load 8.98 (one hold of the lock; the gate waited 39 minutes for
another lane's hold). Before: origin/main 00e8d0eaa, run `bfs2-rc8-base-00e8d0e-20261208-a`.
After: bac0abd4c, run `bfs2-rc8-head-bac0abd-20261208-a`. Each half is one paired run with its
own Linux guest, 6 pairs, round size 8, 48 matched samples per row; both halves' series are
recorded with `vigil-cli breenix bench record`. Rig paired medians (Breenix over Linux, times)
with their 95% bootstrap intervals:

| row | before | after | verdict |
|---|---|---|---|
| disk.sequential-write | 1.179 [1.114, 1.350] | 1.170 [1.027, 1.224] | no change |
| disk.sequential-read | 0.991 [0.957, 1.035] | 0.987 [0.930, 1.033] | no change |
| disk.fsync | 0.262 [0.143, 0.319] | 0.265 [0.244, 0.293] | no change |
| disk.create | 1.402 [1.353, 1.516] | 1.286 [1.220, 1.321] | moved down |

Prediction against result: sequential-write, sequential-read and fsync held (no change). Create
was predicted not to move and moved down by the interval rule. Its sides' medians: Breenix 65.36
to 63.34 ms per 10,000 creates, Linux 44.84 to 49.49 ms, so most of the ratio's move is on the
Linux side. A 3-pair simulator A/B of small-files (main, then the head, load 11.8-12.7) gives
create medians of 9.42 and 9.15 us over 12 samples each, with the pairs overlapping; this round
does not attribute create's move to fix 7 or fix 8. No row moved up.

## Outcome

sequential-write did not move, so this round is a draft PR with the attribution. The writer
waits for the commit worker; the worker's serial device phase is the stream's largest cost,
and the bounded fixes here (one copy less per staged byte, the front pricing defect) take about
2% of the worker's time on the simulator. The next decision is structural: overlap the worker's
device writes with its drain and preparation (asynchronous virtio submission, or a second
stage that writes staged runs while the worker prepares the next ones).

The branch merged origin/main (eec8511f8) after the sitting; the merge's checks are in the PR.
