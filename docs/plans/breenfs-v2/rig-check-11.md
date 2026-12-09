# BreenFS v2 rig check 11 (DEV-316(3))

Rig check 10 left the deferred unlink edits as the teardown's largest part: 99.94 ms of the
106 rmdirs' settlement, each deferred unlink replayed through its own `staged_whole`. This
round attributes that settlement and small-files' sync by stage, plans a run of removals as one
batch in the B-tree edit path, and measures the result.

## Attribution

One profile boot, in one hold of the lock, on the instrumented kernel 03425bda7 (main
bba3b7faf plus profile-only stage timers). A probe built from main's bbench starts the
profiler just before one phase and stops it just after: the walk case's teardown (remove the
tree, then sync), and each small-files phase (create, stat, unlink, sync) in its own capture.
Each sample is tagged with the stage the kernel thread was in (front-end replay of an unlink,
rmdir or create, the commit worker's drain, orphan reclaim, reap and fence, encode, device),
and the tags' sums are reconciled with `/proc/stat` summed over the four vCPUs.

| capture | `/proc/stat` busy, ms | sampled, ms | error |
|---|---:|---:|---:|
| walk teardown | 183 | 181.7 | 0.7% |
| small-files create | 78 | 77.4 | 0.8% |
| small-files stat | 30 | 30.2 | 0.8% |
| small-files unlink | 76 | 74.6 | 1.8% |
| small-files sync | 232 | 230.6 | 0.6% |

### Teardown: where the rmdirs' deferred unlink edits go

The 107 rmdirs took 121.7 ms, 117.0 ms of it in the mount lock that settles the front end
(`front_materialize`, 100 settlements). Inside it, the 10,000 deferred unlinks replay one at a
time, each as a staged operation of five B-tree edits (50,000 edits):

| stage of the settlement | ms | us per unlink |
|---|---:|---:|
| Staged pass: lookups, the bucket and index reads, encodes | 17.44 | 1.74 |
| Plan each edit (`btree::plan`): walk, copy shared nodes, size the pool | 51.90 | 5.19 |
| of which shells and spare nodes allocated for the pool | 27.56 | 2.76 |
| Reserve the plan's addresses and map room | 0.31 | 0.03 |
| Apply each edit (`txn.change`: search, then the B-tree change and leaf rewrite) | 44.00 | 4.40 |
| of which space frees (node releases) | 0.11 | 0.01 |
| Journal and replay-log record (`log_change`) | 0.41 | 0.04 |
| **Sum of stages** | **114.06** | **11.41** |
| Settlement, timed around it | 117.01 | |

The stages sum to 97.5% of the settlement. Per-entry B-tree edits (plan and apply, 95.9 ms)
are the settlement; space frees (0.11 ms) and the journal (0.41 ms) are not. The rest of the
teardown is the probe's own kernel time (unlinkat, getdents64 and the walk, 38.8 ms), orphan
reclaim in the checkpoint (18.2 ms) and other checkpoint work (6.3 ms).

### Small-files sync, by phase

Guest CPU summed over the four vCPUs. Breenix's sync capture is the profiled boot; the medians are rig
check 10's after-run (unprofiled, 24 samples), whose Linux side is the comparison:

| phase | Breenix profiled, ms | Breenix rig check 10, ms | Linux rig check 10, ms |
|---|---:|---:|---:|
| create | 78 | 60.5 | 40 |
| stat | 30 | 12 | 0 |
| unlink | 76 | 42 | 30 |
| sync | 232 | 202 | 0 |

In the create, stat and unlink captures, 14.7, 15.1 and 37.2 ms are the commit worker
replaying the earlier creates (a checkpoint the front end asked for at 8,192 entries). The
sync's 232 ms splits as:

| sync stage | ms |
|---|---:|
| Worker replay of the frozen front-end unlinks (`prepare_attempt`) | 93.1 |
| Drain dirty pages | 33.5 |
| Orphan reclaim | 26.2 |
| Reap and fence | 25.5 |
| Kernel threads, untagged | 18.1 |
| Worker replay of creates | 11.0 |
| Prepare files (encode) | 9.0 |
| Device CPU | 6.2 |
| IRQ | 5.4 |
| Other checkpoint work and other processes | 2.5 |

The worker's unlink replay is the same per-change path as the teardown's settlement: its
8,190 unlinks spend 15.15 ms in the staged pass, 41.43 ms planning (23.55 ms of it pool
allocation), 0.26 ms reserving and 33.97 ms applying. Linux's sync spends no measurable CPU.

## The fix

A run of deferred removals replays as one operation whose edits are planned and applied as
B-tree batches (`Files::remove_batch`, kernel/src/fs/breenfs/ops.rs):

- The staged pass runs each removal in turn against one staged list, so each read sees the
  removals before it, exactly as one at a time.
- The list keeps each key's last edit (the parent directory's inode is written once, not once
  per name) and is sorted by tree and key.
- `btree::plan_batch` plans one group per leaf: from the first unplanned key, the following
  keys below the leaf's upper bound, while the leaf the group leaves can still split into two
  nodes that fit. A group reserves what one change does (one path of shells, two leaf spares,
  2h+1 internal spares), with the group's growth and shrink at its leaf.
- `btree::change_batch` makes the same groups: one descent per group, the group's keys
  applied in the leaf, then the usual pack, relink and rebalance on the way up. Node releases
  for the copied path are made once per group.
- A batch takes no EXTENT edit and no count change. If its staged pass or its plan refuses,
  the transaction is unchanged and the removals replay one at a time, which meets the same
  refusal at the same removal.

The front end's settlement (`front_materialize`), its frozen-list apply, the commit worker's
replay of the frozen front list, and the replay-log rounds hand runs of `Change::Remove`
(at most 64) to the batch and replay the other changes as before. Deviation, in one
sentence: with no replay log, the settlement takes the whole deferred list in one pass rather
than 15-record pages, because the pages exist only to reserve log room.

Test: `rmdir_settles_front_end_unlinks_in_leaf_batches` (breenfs-host-tests,
`frozen_generation.rs`) defers 300 unlinks in one directory, rmdirs it, and counts tree walks:
1,504 one change at a time (batching off), 25 with the batch. It checks the directory's
items are gone, each file is an orphan until the next checkpoint, and that checkpoint leaves
no item of the 300 files.

Simulator (walk and small-files, one round of three, the rig's image):

| | before | after |
|---|---|---|
| walk teardown, ms | 198.4-205.1 | 143.8-153.2 |
| foreground settlement holds, ms | 164.5 | 106.9 |
| small-files sync, ms | 203.8-217.0 | 175.0-183.0 |
| worker front replay (apply-touches), ms | 74.9 | 34.1 |

Crash set (`breenfs-sim.sh crash --set full`): 11,113 checks over 1,520 workloads, 0 failures.

## Paired sitting: prediction (written before the sitting)

One hold of the lock. Before: origin/main (79aac665d, merged into the head) in a detached worktree. After: the head. (The
predictions above were written against 0983527bc; main then took #3651, a virtio-blk change, and
the head merged it, so both halves carry it and the predictions stand.) Each half
is one paired run with its own Linux guest, cases walk and small-files, 6 pairs (`--count 6`),
round size 4: disk.walk-teardown, disk.small-files-sync, disk.unlink, disk.create and
disk.walk (disk.stat comes with them). Deviation, in one sentence: the brief's "6 pairs" and
"3 pairs" are read as rig check 10's `--count 6 --round-size 4` per half, so the two sittings
compare directly.

- disk.walk-teardown: moves down. The settlement (about 100 ms of the teardown's 160.5 ms
  unprofiled guest CPU) should fall to about 25-40 ms: the staged pass stays, planning and
  applying drop to one walk per leaf group. Teardown guest CPU about 85-105 ms; paired median
  from rig check 10's 4.883 to about 2.7-3.4, intervals separated.
- disk.small-files-sync: moves down. The worker's unlink replay (about 80 ms unprofiled) should
  fall to about 20-30 ms, and the sync waits on it: sync guest CPU from 202 to about 140-160
  ms, paired median from 3.636 to about 2.9-3.3, intervals separated.
- disk.unlink, disk.create, disk.walk, disk.stat: no change. The foreground unlink only queues
  the change, creates replay one at a time as before, and the walk makes no edit. (The
  simulator moved create down by removing a create's wait on the worker's replay; the rig's
  gap between cases may already hide that wait, so the prediction stays no change.)
- No row moves up.

## Paired sitting: result

Before: 79aac665d (detached worktree), run `dev316-td3-before-79aac665d-20261209-a`. After:
61fad3865, run `dev316-td3-after-61fad3865-20261209-b`. Each half is one paired run with its
own Linux guest, 6 pairs, round size 4, 24 matched samples per row, and both halves' series
are recorded with `vigil-cli breenix bench record`. Both boot the image and bbench probes that
`build-breenix` built at 91163206c with RIG.md's pinned stage inputs, each with its own tree's
kernel (the commits since change only kernel, test, tool and plan paths).

Deviation, in one sentence: the after half ran in a second hold of the lock two minutes after
the first, under a fresh run name, because the gate's boot_tests build had replaced the
stamped kernel and the rig refused it (restamped, then run).

Rig paired medians (Breenix over Linux, times) with their 95% bootstrap intervals, from
`geomean.py --before`:

| row | before | after | verdict |
|---|---|---|---|
| disk.walk-teardown | 4.707 [4.351, 5.175] | 2.859 [2.489, 2.910] | moved down |
| disk.small-files-sync | 3.525 [3.308, 3.588] | 3.113 [2.931, 3.157] | moved down |
| disk.unlink | 0.766 [0.729, 0.786] | 0.765 [0.731, 0.800] | no change |
| disk.create | 1.197 [1.149, 1.263] | 1.218 [1.164, 1.250] | no change |
| disk.walk | 2.228 [2.058, 2.288] | 2.176 [2.058, 2.256] | no change |
| disk.stat | 1.052 [0.992, 1.061] | 1.011 [0.988, 1.064] | no change |

OS headline geomean (its three rows): 2.685 [2.570, 2.711] after.

Guest CPU summed over the four vCPUs, median per phase over the 24 samples (ms):

| phase | Breenix before | Breenix after | Linux before | Linux after |
|---|---:|---:|---:|---:|
| walk teardown (remove and sync) | 184.0 | 83.0 | 40.0 | 30.0 |
| small-files create | 68.0 | 64.0 | 50.0 | 40.0 |
| small-files stat | 14.0 | 12.0 | 10.0 | 5.0 |
| small-files unlink | 50.0 | 46.0 | 30.0 | 30.0 |
| small-files sync | 217.5 | 165.5 | 0.0 | 0.0 |

Prediction against result: walk-teardown and small-files-sync moved down and the other four
rows held, as predicted; no row moved up. Both paired medians landed inside the predicted
ranges (2.859 in 2.7-3.4, 3.113 in 2.9-3.3). The teardown's guest CPU fell by 101 ms to 83 ms,
a little below the predicted 85-105; the sync's fell by 52 ms to 165.5 ms, above the predicted
140-160: the worker's unlink replay shrank, and the sync's other stages (drain, orphan reclaim,
reap and fence, about 85 ms profiled) stay.

After the crash set ran, d2_edit_cost found that a single edit now read one leaf slot weight
more than before (an unlink read 12 against its bound of 10); 7cbf7f3a3 gives a batch's last
change its group of one without the lookup, which leaf_group returned already, so the crash
set's result holds for the head.

## Gate

The ARM64 service-sequence gate, one boot on the max profile at 61fad3865: the structure
preflight passed 109/109 (#3647 is closed). The boot failed one boot test,
`process:page_table_custody_disposition_gate` F4, whose exact custody counts predate main's
user clock page (#3642): every new page table now maps it, adding one leaf recorded and
released and three table frames. Filed as #3652; this branch does not touch page tables or
process memory.
