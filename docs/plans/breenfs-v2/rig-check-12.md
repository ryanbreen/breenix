# BreenFS v2 rig check 12 (DEV-318(2))

Rig check 11 left small-files' sync at 165.5 ms of guest CPU against Linux's 0, with the
worker's unlink replay batched and the drain, orphan reclaim and reap and fence untouched. This
round attributes the sync phase per checkpoint step, fixes the two largest steps it can, and
measures the result.

## Attribution

One profile boot, in one hold of the lock, on the instrumented kernel 1fb5a6332 (main
b05313e85 merged at ebaf9df03, plus profile-only step timers). The probe from rig check 11
captures the small-files case's sync phase three times. Each sample is tagged with the
checkpoint step the kernel thread was in, and the step guards also time each step's wall
time on the commit worker. The tags' sums are reconciled with `/proc/stat` summed over the four
vCPUs:

| capture | `/proc/stat` busy, ms | sampled, ms | error |
|---|---:|---:|---:|
| sync 1 | 150 | 151.7 | 1.2% |
| sync 2 | 170 | 168.1 | 1.1% |
| sync 3 | 153 | 155.5 | 1.7% |

### What the sync contains

The sync completes two checkpoints. Generation N was frozen during the create phase, when the
front end reached 8,192 deferred changes; its preparation (replaying the frozen creates and
draining their dirty pages) runs on the commit worker from the create phase into the sync.
Generation N+1 holds the 8,195 unlinks (40,975 B-tree edits, batched since rig check 11) and the
1,311 creates that an unlink cancelled, and it reclaims the unlinked files' orphans. The commit
worker is busy from N's freeze to the end of the sync, so the sync waits on its work.

### Sync CPU by step

Median of the three captures, guest CPU summed over the four vCPUs (ms):

| step | ms | grows with dirty files |
|---|---:|---|
| Drain dirty pages (stage each file's runs, place and edit its extent and inode) | 30.3 | yes |
| Replay of the frozen unlinks (batched) | 23.9 | yes |
| Orphan reclaim (delete the unlinked files' items) | 23.4 | yes |
| Settle: allocation (claim, reference counts, PENDING and FREE edits) | 23.0 | yes |
| Replay of the cancelled creates | 9.5 | yes |
| Checksums (CRC32C over node images and data) | 8.1 | yes |
| Submit data writes | 5.8 | yes |
| Device driver CPU | 5.5 | yes |
| Kernel threads, untagged | 5.0 | |
| Install the new view | 4.9 | yes |
| IRQ | 4.6 | |
| Stage node images | 2.8 | yes |
| Other processes | 2.0 | |
| Data checksum check | 1.8 | yes |
| Next view | 1.5 | |
| Encode nodes | 1.2 | yes |
| Node write wait (CPU) | 0.8 | |
| Prepare files, other | 0.5 | |
| Range check | 0.25 | |
| Freeze, superblock write, retire decodings | under 0.3 each | no |

About 140 ms of the roughly 155 ms busy is CPU work that grows with the number of dirty files:
drain, replay, orphan reclaim, allocation, checksums and submission. The freeze and the commit
record (superblock write and flush) are constant and below 0.4 ms together. Device wait is
small: per sync the device takes 596 writes (38.3 MB) and 4 flushes, and the worker waits about
15.6 ms of wall time for it (data flush 10.8, node writes 4.6, superblock flush 0.18).

Wall time per step on the commit worker (median ms): reap 47.0 (orphan reclaim 23.3 within it),
drain 34.5, replay 24.9, settle 23.5, checksum 14.2, data flush 10.8, submit data 10.1, prepare
files 8.9, data check 6.7, node write wait 4.6, install 3.3, stage nodes 2.7, encode 1.6, next
view 1.5, superblock write 0.19, superblock flush 0.18, freeze 0.02.

The simulator's call tree for the preparation (576 samples) agrees with this split. It also
shows that N's create replay (one `create_born` per file, about 47 ms of worker CPU over the
case, 9.5 ms of it in the sync window) and the drain both pay for a full staged operation per
file: in the drain, each small file's last partial block took the unaligned copy path, read the
block it replaced, and wrote the inode twice.

## The fixes

**Fix 1, the drain (30.3 ms).** A frozen generation's drain of one dirty run calls
`Files::drain_filled` (kernel/src/fs/breenfs/ops.rs). The run starts on a block boundary and is
staged as whole blocks, with the bytes past EOF in its last block written as 0. Only the inode's
nblocks changes, so the drain makes one inode edit, does not read the block it replaces, and no
longer stamps the inode and then restores its size and stamps with a second write. The bytes
past EOF were the old block's tail, which the trim rule already keeps at 0; 0 is the value POSIX
requires there. Test: `a_drain_of_a_partial_block_keeps_size_and_stamps_and_zeroes_the_tail`
(breenfs-host-tests, tests/ops.rs) drains a 128-byte file whose page holds stale bytes past EOF.
It checks that no device read is made, that size and stamps are kept, that nblocks is 1, and
that after a remount the block holds the data followed by zeros.

**Fix 2, the create replay.** A run of up to 64 deferred creates (`Change::Born`) replays as one
batch (`Files::create_batch`), using the leaf-batched B-tree edits that rig check 11 built for
removals. Each birth's staged pass sees the ones before it. The tree's next inode number is
read through the staged list (`Files::next_inode`), so the batch leaves the same counter as
creating the files one at a time. A refusal leaves the view unchanged and the creates replay
one at a time. The worker's replay of the frozen list, the replay-log rounds and the front
end's settlement (`front_materialize`), the three callers, take the batch through `replay_batch`. Test:
`front_end_creates_settle_in_leaf_batches` (breenfs-host-tests, `frozen_generation.rs`) makes
300 front-end creates, each with a write, then a mkdir that settles them. Settling one at a
time took 1,204 tree walks; the batch takes 15. The test checks each name's inode number and
link count before and after a checkpoint and remount, and that later inode numbers do not
collide.

Not fixed this round: orphan reclaim (23.4 ms) and allocation settle (23.0 ms), which are next
in size.

Durability is unchanged: sync still returns only after both checkpoints' data, nodes and
superblocks are written and flushed.

Simulator against main (small-files, the rig's image, 3 rounds of 2 samples, the two binaries
alternating), medians:

| | main | head |
|---|---:|---:|
| small-files sync, ms | 149.1 | 102.9 |
| worker create replay (apply-touches), ms | 43.5 | 11.4 |
| drain dirty, ms | 33.4 | 26.1 |
| orphan reclaim and settle (prepare-reap), ms | 15.6 | 15.4 |
| create, us per file | 8.33 | 8.57 |

The create ranges overlap (8.0-8.4 against 8.1-8.9), and an earlier pair of runs in the other
order measured 8.23 against 8.27, so the simulator does not show a create change.

Crash set (`breenfs-sim.sh crash --set full`) at the head's code: 11,113 checks over 1,520
workloads, 0 failures.

## Paired sitting: prediction (written before the sitting)

One hold of the lock. Before: origin/main (b05313e85, merged into the head) in a detached
worktree. After: the head. Each half is one paired run with its own Linux guest, cases fsync,
sequential, walk and small-files, 6 pairs (`--count 6`) at round size 4, as in rig check 11.
Rows judged: disk.small-files-sync, disk.fsync, disk.sequential-write, disk.walk-teardown and
disk.create.

- disk.small-files-sync: moves down. In the profile, the sync window holds the end of N's
  preparation (its 30.3 ms drain) and N+1's preparation. The batch takes about 30 ms off N's
  create replay, which runs before the drain on the same worker, so the drain starts earlier.
  The drain itself loses about 7 ms. Sync guest CPU from rig check 11's 165.5 ms to about
  120-145 ms. The paired median falls from rig check 11's 3.113 to about 2.5-2.9, with
  intervals separated from the before half.
- disk.create: no change. The foreground create path is unchanged. The worker's replay during
  the create phase gets cheaper, but in rig check 11 the create row did not track the worker.
- disk.fsync, disk.sequential-write: no change. Their drains change from two inode writes to
  one per file, which is small next to a 4 KiB fsync's commit or a 1 GiB write.
- disk.walk-teardown: no change. The teardown is removals and a sync with little to
  drain.
- No row moves up.

## Paired sitting: result

One hold of the lock, starting 04:04 ET. Before: b05313e85 (detached worktree), run
`dev318-sync-before-b05313e85-20261209-a`. After: b484287fc, run
`dev318-sync-after-b484287fc-20261209-a`. Each half is one paired run with its own Linux guest,
6 pairs at round size 4, 24 matched samples per row. Both halves' series are recorded with
`vigil-cli breenix bench record`. Both halves boot the image and bbench probes that
`build-breenix` built at ebaf9df03 with RIG.md's pinned stage inputs, and each boots its own
tree's kernel. The commits since ebaf9df03 change only kernel, test, tool and plan paths.

Rig paired medians (Breenix over Linux, times) with their 95% bootstrap intervals, from
`geomean.py --before`:

| row | before | after | verdict |
|---|---|---|---|
| disk.small-files-sync | 3.052 [2.985, 3.093] | 2.515 [2.292, 2.577] | moved down |
| disk.fsync | 0.254 [0.183, 0.280] | 0.259 [0.190, 0.272] | no change |
| disk.sequential-write | 0.998 [0.934, 1.474] | 1.018 [0.964, 1.054] | no change |
| disk.walk-teardown | 2.694 [2.581, 2.757] | 2.783 [2.644, 2.935] | no change |
| disk.create | 1.196 [1.182, 1.211] | 1.214 [1.154, 1.239] | no change |

The run's other rows: disk.sequential-read, disk.walk, disk.stat and disk.unlink show no change.
OS headline geomean (its six rows), after: 1.265 [1.166, 1.306].

Guest CPU summed over the four vCPUs, median per phase over the 24 samples (ms), from the runs'
receipt counters:

| phase | Breenix before | Breenix after | Linux before | Linux after |
|---|---:|---:|---:|---:|
| small-files create | 60.0 | 60.0 | 40.0 | 40.0 |
| small-files stat | 11.0 | 11.0 | 5.0 | 10.0 |
| small-files unlink | 44.5 | 44.0 | 30.0 | 30.0 |
| small-files sync | 155.0 | 112.5 | 0.0 | 0.0 |
| walk teardown | 78.0 | 78.0 | 30.0 | 30.0 |

Prediction against result: small-files-sync moved down, and the other four judged rows held, as
predicted; no row moved up. The paired median, 2.515, is at the low edge of the predicted
2.5-2.9. The sync's guest CPU fell by 42.5 ms to 112.5 ms, below the predicted 120-145 ms.
The prediction started from rig check 11's after half (165.5 ms), but main's sync measured
155.0 ms in this sitting. The 42.5 ms drop is close to the simulator's 46 ms.

## Gate

The ARM64 service-sequence gate ran one boot on the max profile at 10f115253, which is the head
with main a8d7ce057 merged; that main includes #3659, the F4 custody fix for #3652. The
structure preflight passed 109/109, the boot had 0 boot-test failures, and the gate passed.
The sitting's head, b484287fc, differs from 10f115253 only by that merge, which touches
process memory, the user clock and teardown tracing, none of them BreenFS paths.

## Tests and checks

- New: `a_drain_of_a_partial_block_keeps_size_and_stamps_and_zeroes_the_tail` and
  `front_end_creates_settle_in_leaf_batches`.
- Default runs, once at the fixes' code: vfs-host-tests 747 passed; breenfs-host-tests 420 in
  its library and its integration tests passed; tools/breenfs passed. breenfs-sim has no unit
  tests; its crash set is above.
- Builds: the x86-64 kernel, the aarch64 kernel and the aarch64 profile kernel add no warning.
  breenfs-host-tests prints one warning (three `OpenCache` variants unused) from
  kernel/src/fs/vfs/path_cache.rs, which this branch does not touch.
