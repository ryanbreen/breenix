# BreenFS v2 rig check 13 (DEV-319(3))

Rig check 12 (#3660) moved disk.small-files-sync to 2.515. Of that sync's CPU, orphan reclaim
(about 23.4 ms) and allocation settle (about 23.0 ms) were left, both growing with the number of
dirty files. Its review left one Minor: a batch of 64 deferred creates with 255-byte names can
need nine B-tree nodes when the plan sized eight, and a failed extra allocation during
foreground settlement latches EIO. This round fixes the Minor, attributes both steps per
sub-step, fixes both, and measures the result.

## The Minor: a planned batch only lands in leaves its plan sized

`btree::plan_batch` groups a batch's changes by leaf (`leaf_group`) and reserves each group's
nodes. A group stops early when its leaf would grow past the split limit, and the changes after
it land in the same leaf on the next walk, which the plan did not size. Each create of a 255-byte
name adds a 264-byte DIR_ENTRY, a 264-byte DIR_INDEX and a 160-byte INODE, so 64 of them in one
directory can overflow a leaf twice. The change:

- `LeafGroup` records that the leaf's size, not its bound, ended the group, and
  `btree::plan_batch` (and `Transaction::plan_batch`) returns false for such a batch. The plan
  is dropped before the first change.
- `Files::create_batch` and `Files::remove_batch` then halve the batch until each part's plan
  holds (`Files::batches`), and return how many leading entries they made. A part of one change
  that still cannot be planned is refused as before, and the caller replays the rest one at a
  time.
- A planned merge (`rebalance`) of the first leaf with its right sibling is skipped while the
  batch's next change lands in that sibling, so the next walk finds the leaf the plan sized.

Test: `a_planned_batch_of_long_names_takes_no_heap_request` (breenfs-host-tests,
`nomem_latch.rs`). It plans 64 creates of 255-byte names and halves until each part's plan
holds; it requires more than one part. It then makes each part, after the parts before it, with
every heap request after the plan refused, and checks that each part succeeds and that the
directory holds all 64 names. On main, adapted to main's API, the batch of 64 fails with "heap
request 1 of 3 refused".

## Attribution

One profile boot, in one hold of the lock (05:04 ET), on the instrumented kernel eb3e00cdd: main
e4dc743c6, the Minor's fix, and profile-only step timers inside orphan reclaim (check, item read,
edit) and settlement (promotion, ROOT records, FREE claims, REF reads, REF and DEAD edits,
PENDING runs, and count reads). The probe from rig check 12 captures the small-files case's sync
three times. Samples are tagged with the step the kernel thread was in and reconciled with
`/proc/stat` summed over the four vCPUs:

| capture | `/proc/stat` busy, ms | sampled, ms | error |
|---|---:|---:|---:|
| sync 1 | 108 | 110.6 | 2.4% |
| sync 2 | 115 | 115.3 | 0.2% |
| sync 3 | 115 | 111.7 | 2.9% |

Median CPU of the steps this round targets (ms), with the step timers' call counts:

| step | CPU, ms | calls |
|---|---:|---:|
| Orphan reclaim: delete the items, the ORPHAN record and the TRIM item | 20.9 | 8,195 orphans |
| Orphan reclaim: read the inode's items | 2.7 | 8,195 |
| Orphan reclaim: check the ORPHAN record and the inode | 2.5 | 8,195 |
| Settle: REF and DEAD edits | 9.4 | 14,007 |
| Settle: FREE claims of new allocations | 5.8 | 5,564 |
| Settle: REF reads | 1.8 | 8,448 |
| Count reads (`Transaction::count`) | 1.8 | 8,443 |
| Settle, rest of the loop | 0.45 | |

Orphan reclaim is about 26.1 ms and allocation settle about 19.2 ms. Each orphan paid one tree
walk per item and one for its ORPHAN record; the edit samples are mostly node copies
(`memcpy`) and transaction map lookups. Settlement paid one claim walk per new allocation and one
REF edit walk per head. Outside these steps, the unlink replay (25.7 ms) is the largest single
step; this round does not change it.

## The fixes

**Orphan reclaim.** `reclaim_orphans` checks each orphan as before (its ORPHAN record is empty, its
inode is unlinked and not a directory, and an open file waits), then collects its items, its
ORPHAN record and its TRIM item into a run of one tree's orphans, at most 1,024 items
(`ORPHAN_BATCH`). A run's keys are sorted and deleted as one batch, one walk per leaf
(`Transaction::delete_batch`), and the data references of its EXTENT items are released after
the batch, as each delete released its own. The transaction counts the same changes. The deletes
are made in the same commit preparation as before, so crash consistency is unchanged: a crash
before that generation's superblock keeps the previous generation with its ORPHAN records, and a
crash after it finds the orphans' items deleted.

**Allocation settle.** `settle_heads` takes up to 512 heads in address order and settles them as
`apply_head` settles each. Their FREE claims go first: a run of adjacent new allocations inside one
FREE item is one edit of that item (`space::claim_all`), and each allocation must still lie inside
one FREE item. Their REF and DEAD edits then go as one space-tree batch, one walk per leaf. Each
head's count and REF are read before the batch, as `apply_head` reads them before its own edits.
An edit that changes a count opens a new head, which a later pass settles, as after `apply_head`.
Recovery, which bounds its space edits per walk, and a refused list take one head at a time. The
B-tree reports each batched change to the store (`item_changed`) as the leaf makes it, so the
transaction's FREE total stays exact.

Test: `claim_all_takes_adjacent_claims_from_their_free_item` (breenfs-host-tests,
`free_space.rs`) claims adjacent allocations, a gap and a whole item, and checks the FREE items
left. It also checks that a claim that leaves its FREE item, or overlaps the claim before it, is
refused.

Durability is unchanged: sync still returns only after both checkpoints' data, nodes and
superblocks are written and flushed.

Simulator against main (small-files, the rig's image, 5 samples each):

| | main | head |
|---|---:|---:|
| small-files sync, ms (range) | 118.6-130.0 | 69.3-76.4 |
| orphan reclaim and settle (prepare-reap), ms | 34.4 | 15.0 |

Crash set (`breenfs-sim crash --set full`) at the head's code: 11,113 checks, 0 failures.

## Paired sitting: prediction (written 05:18 ET, before the sitting)

One hold of the lock. Before: origin/main (e4dc743c6, merged into the head) in a detached
worktree. After: the head. Each half is one paired run with its own Linux guest, cases fsync,
sequential, walk and small-files, 6 pairs (`--count 6`) at round size 4, as in rig check 12.
Rows judged: disk.small-files-sync, disk.fsync, disk.sequential-write, disk.walk-teardown and
disk.create.

- disk.small-files-sync: moves down. The fixes target about 45 ms of the sync's 108-115 ms of guest
  CPU; the simulator took 56% off orphan reclaim and settle. Expect about 25-35 ms less sync CPU
  (to about 75-90 ms). In rig check 12, 42.5 ms less sync CPU moved the paired median by 0.54, so
  this round's median should fall from about 2.5 to about 1.9-2.3, with intervals separated from
  the before half.
- disk.walk-teardown: no change or down. The teardown unlinks the walked tree's files, and the
  sync after it reclaims their orphans, now in batches; whether that share of the teardown is
  large enough to separate the intervals is not known from this round's profile, which captured
  small-files only.
- disk.create: no change. The create path is unchanged; the worker's settlement during the
  create phase gets cheaper, but the create row did not track the worker in rig check 12.
- disk.fsync, disk.sequential-write: no change. A 4 KiB fsync settles a few heads and reclaims
  no orphans; a 1 GiB write settles few, large allocations.
- No row moves up.

## Paired sitting: result

One hold of the lock, starting 05:26 ET. Before: e4dc743c6 (detached worktree), run
`dev319-sync2-before-e4dc743c6-20261209-a`. After: d6c882be4, run
`dev319-sync2-after-d6c882be4-20261209-a`. Each half is one paired run with its own Linux guest,
6 pairs at round size 4, 24 matched samples per row. Both halves' series are recorded with
`vigil-cli breenix bench record`. Both halves boot the image and bbench probes that
`build-breenix` built at d6c882be4 with RIG.md's pinned stage inputs, and each boots its own
tree's kernel. The brief's rig rules name 3 pairs and its measurement step names 6; this round ran 6,
as rig check 12 did.

Rig paired medians (Breenix over Linux, times) with their 95% bootstrap intervals, from
`geomean.py --before`:

| row | before | after | verdict |
|---|---|---|---|
| disk.small-files-sync | 2.465 [2.346, 2.570] | 2.120 [1.949, 2.210] | moved down |
| disk.fsync | 0.273 [0.168, 0.297] | 0.292 [0.176, 0.297] | no change |
| disk.sequential-write | 1.003 [0.932, 1.034] | 1.074 [1.008, 1.167] | no change |
| disk.walk-teardown | 2.821 [2.692, 2.946] | 2.664 [2.541, 2.697] | no change |
| disk.create | 1.201 [1.148, 1.218] | 1.223 [1.157, 1.251] | no change |

The run's other rows: disk.sequential-read moved up, 0.923 [0.906, 0.954] before against
0.998 [0.967, 1.054] after. Its own medians: Breenix 41.56 ms before and 43.58 ms after, Linux
44.40 ms and 42.73 ms, so both guests moved. The read is a warm 1 GiB read after the write's
fsync; it runs no orphan reclaim and no settlement, and this round found no code path by which the
change reaches it. That is a code reading, not a measurement. disk.walk, disk.stat and disk.unlink
show no change. OS headline geomean (its six rows), after: 1.254 [1.158, 1.265].

Guest CPU summed over the four vCPUs, median per phase over the 24 samples (ms), from the runs'
receipt counters:

| phase | Breenix before | Breenix after | Linux before | Linux after |
|---|---:|---:|---:|---:|
| small-files create | 64.0 | 64.0 | 50.0 | 40.0 |
| small-files stat | 12.0 | 12.0 | 0.0 | 10.0 |
| small-files unlink | 47.0 | 48.0 | 30.0 | 30.0 |
| small-files sync | 119.0 | 88.5 | 0.0 | 0.0 |
| walk teardown | 84.5 | 75.0 | 30.0 | 30.0 |

Prediction against result: small-files-sync moved down, to 2.120, inside the predicted 1.9-2.3;
its sync's guest CPU fell by 30.5 ms to 88.5 ms, inside the predicted 25-35 ms and 75-90 ms.
disk.walk-teardown, predicted no change or down, shows no change: its teardown CPU fell 9.5 ms
and its intervals overlap at 2.692-2.697. disk.create, disk.fsync and disk.sequential-write held,
as predicted. The prediction that no row moves up failed: disk.sequential-read moved up.

## Re-measure after main's lock fix (DEV-321(4))

Main's #3663 (`SpinLock` for directory descriptors, kernel only) was merged into the branch
(65c13e1a9). One hold of the lock, starting 05:59 ET. Before: origin/main 1d6c63639
(detached worktree), run `dev321-sync2-before-1d6c63639-20261209-a`. After: 65c13e1a9, run
`dev321-sync2-after-65c13e1a9-20261209-a`. Each half is one paired run with its own Linux guest,
cases sequential and small-files, 6 pairs at round size 4, 24 matched samples per row, both
series recorded with `vigil-cli breenix bench record`. The image and bbench probes are the ones
`build-breenix` built at d6c882be4 (the commits since change only kernel, docs and tests), and
each half boots its own tree's kernel.

| row | before | after | verdict |
|---|---|---|---|
| disk.sequential-read | 0.955 [0.863, 1.009] | 0.955 [0.924, 0.974] | no change |
| disk.small-files-sync | 2.320 [2.115, 2.469] | 1.966 [1.762, 2.208] | no change |
| disk.sequential-write | 1.097 [1.016, 1.175] | 1.063 [0.898, 1.176] | no change |
| disk.create | 1.192 [1.163, 1.266] | 1.182 [1.125, 1.324] | no change |

The sequential-read move of the first sitting did not reproduce. In this sitting both guests'
reads were slower in the after half (Breenix median 41.07 to 46.86 ms, Linux 43.47 to 49.04 ms)
and the paired median held at 0.955. By code reading, a writable mount's read goes through
`file_map::read_cached` and the atime `touch`, which records atomics only; neither reaches
orphan reclaim or settlement. With the second sitting's read times moving together on both
guests and the paired median unchanged, the first sitting's move is not reproduced at this
head; this sitting gives no sign of a cause in the diff.

disk.small-files-sync fell by about the same amount as in the first sitting (0.354 against
0.345), and the sync's guest CPU fell from 108.5 to 89.0 ms (median of 24), but the intervals
overlap at 2.115-2.208, so by the rule this sitting shows no change. Its after-half round ratios
are 1.921, 1.710, 1.814, 2.011, 2.380 and 2.037; round 5 widens the interval.

## Gate

The ARM64 service-sequence gate at the merged head (d99890a6b, with main cf87bf0d0) stopped in
its structure preflight, 108/109: `sync_lock_types_structure` refuses the raw `spin::Mutex` in
kernel/src/syscall/open_directory.rs, which main's #3656 added; origin/main holds the same file, so this source
check refuses it there too, and this branch does not touch that file. The gate then ran one boot on the max profile
at d6c882be4, the sitting's head, before main's merge: the structure preflight passed 109/109,
the boot had 0 boot-test failures, and the gate passed. The merge of cf87bf0d0 touches VFS,
namei, syscall, descriptor and profile-slot paths, none of them BreenFS paths. Main's #3663
replaced that raw lock; the gate on this branch's head after merging it is reported in the PR.

## Tests and checks

- New: `a_planned_batch_of_long_names_takes_no_heap_request` (`nomem_latch.rs`) and
  `claim_all_takes_adjacent_claims_from_their_free_item` (`free_space.rs`).
- Changed: three `frozen_generation.rs` checks follow the fixture's smaller SPACE tree (the
  `X1_FREE` count, the atime-copy debt precondition, and the shortage receipts' allowance), as
  described in the PR.
- Default runs at the merged head 687be38f2: vfs-host-tests 754 passed; breenfs-host-tests 422 in
  its library and its integration tests passed; tools/breenfs and breenfs-sim passed.
- Builds: the x86-64, aarch64 and aarch64 profile kernels add no warning. breenfs-host-tests
  prints one warning (three `OpenCache` variants unused) from kernel/src/fs/vfs/path_cache.rs,
  which this branch does not touch.
