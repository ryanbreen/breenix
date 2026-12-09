# BreenFS v2 rig check 14 (DEV-323(2))

Rig checks 10 to 13 (#3649, #3653, #3660, #3661) took disk.walk-teardown from 9.45 to about 2.7
and disk.small-files-sync from 3.6 to about 2.0. This round attributes both rows on main per
syscall and per deferred step, fixes the largest cost and the next one, answers the review
Minors of PR 3661 in the code it touches, and measures the result in one paired sitting.

## Attribution on main

One profile boot in one hold of the sitting lock (06:34 ET), on the profile kernel built from
main 29c03d40d with RIG.md's stage inputs. The phase probe runs each case three times and
captures each phase once a run. Each of the 15 captures reconciles the sampled CPU with `/proc/stat` busy
time summed over the 4 vCPUs; the 15 of 15 captures' errors are 0.0% to 4.5%, inside the 10% bound.
Figures are medians of 3. Syscall times run from entry to exit on the calling thread; worker
steps are the profile's work slots (`unl.*`, `rmd.*`, `re.*`, `fm.*`, `dr.*`, `ck.*`).

Linux's guest figures are from rig check 13's receipts (median of 24, CPU summed over 4 vCPUs):
walk teardown 30 ms CPU and 33.6 ms wall; small-files create 40-50 ms CPU, stat 0-10, unlink 30,
sync 0 (wall 3-6 ms).

### disk.walk-teardown (Breenix busy 87 ms [79, 93], window 96 ms; Linux 30 ms)

| part | ms | of it |
|---|---:|---|
| `unlinkat` of 10,000 files | 25.5 | path walk and front-end unlink 22.2 (front-end unlink 18.5), dirfd 1.7, credentials 0.9, copy-in 0.5, tail 0.3 |
| `unlinkat` of 106 directories (rmdir) | 39.5 | remove 36.6, resolve 2.9; the mount lock's foreground settlement of the deferred unlinks 33.7 |
| of which, settlement of 10,000 deferred unlinks | 33.7 | 200 batches, 50,000 edits: staging 18.5, plan 8.6, apply 5.4, spares 1.0 |
| `sync` | 24.8 | orphan reclaim 9.45 (check 4.0, edit 2.6, item reads 1.5), node wait 5.7, data flush 5.0, node writes 2.2 |
| `getdents64` and `openat` | 1.2 | |
| sum of parts | 91.0 | against 87 ms busy: 4.6% |

The sampled split agrees: kernel time in the probe's syscalls 36.4 ms, the unlink replay 31.2,
orphan reclaim about 9, front-end grant pricing 2.0. The unlink replay's sampled functions are
led by value copies (`memcpy`), two `search` functions and allocation.

### disk.small-files-sync (Breenix 184-209 ms wall; Linux 84-92 ms)

| phase | busy, ms | calling thread | worker and other vCPUs |
|---|---:|---|---|
| create | 87 | `openat` 34.5 (3.45 us), `write` 23.4 (2.34 us), `close` 3.6 | replay of 8,192 creates 13.7 |
| stat | 43 | `newfstatat` 16.3 (1.63 us) | dirty drain 10.9, create replay 7.7, checksums 2.3 |
| unlink | 76 | `unlinkat` 34.7 (3.47 us; front-end unlink 22.1) | kernel threads 23.9, checksums 7.3 |
| sync | 94 (window 95-117) | `sync` 97.3 wall | unlink replay 29.5 (staging 16.6, plan 7.3, apply 4.0), orphan reclaim 22.0 (orphans 14.4: edit 7.7, check 3.9, item reads 1.6), data 13.3 (check 8.0, flush 3.2), files 10.4, checksums 9.1, settle 7.4, node wait 4.6, install 2.9, node writes 2.8 |

Each small-files sample freezes three generations, two of them asked for by the front end
(`front_request`): the create burst reaches FRONT_REQUEST = 8,192 deferred changes at file
8,192, and that generation's checkpoint writes the 8,192 files (data included) during the stat
and unlink phases. The unlinks that follow can no longer cancel those creates, which
`front_cancel` does only within the open generation, so the sync replays 8,193 removals and
reclaims their orphans.

### Largest cost

Replaying deferred unlinks: 33.7 ms of walk teardown's rmdirs and 29.5 ms of small-files' sync,
plus orphan reclaim behind them (9.45 and 22.0 ms). In small-files the whole chain (replay,
reclaim, data writes, and the stat and unlink phases' checkpoint work) exists because the
generation froze part-way through a 10,000-file burst.

## Fixes

1. **Front-end bound 16,384 to 32,768** (`FRONT_MAX`; the request stays at half, now 16,384).
   A 10,000-file create, stat and unlink cycle stays in one open generation and each unlink
   cancels its create. Simulator, alternating A/B, 3 rounds, 10,000 files: small-files sync
   101.2 to 18.6 ms, unlink 4.35 to 3.68 us, create 9.23 to 9.28 us (no change), walk teardown
   161 to 157 ms (no change). At 40,000 files, beyond one generation either way: sync 46.9 to
   90.4 ms and unlink 8.1 to 9.4 us, create 9.95 to 9.86 us; the final sync carries the larger
   last generation. This is a trade made for the 10,000-file working set; iteration 86 found
   65,536 slowed namei and write on the rig, so the sitting's create and walk rows check 32,768.
   Deviation from design 7 4.2 (bound 16,384), recorded in design.md.
2. **One read each of an unlink's bucket, victim inode and parent inode** in
   `Files::unlink_edits` (it read the bucket and the victim's inode twice). Test: the rmdir
   settlement of 300 deferred unlinks finds 916 stored items by point lookup, 1,521 on the old
   code. Simulator, 4 rounds against fix 1 alone: walk teardown 128.6 to 124.3 ms.

The simulator's crash set (`breenfs-sim crash --set full`) after fix 1: 11,113 checks, 0
failures.

## #3661 review Minors in the code touched

- Minor 3: both shortage checks now compute D10-1R's allowance from its definition
  (`d10_allowance`), not from `available_single_root`; the shortage-wait test requires at least
  one refusal where the unit bound, not main's formula, sets it (1 of 3 in the fixture).
- Minor 4: `deferred_creates_of_long_names_settle_in_halved_batches_and_log_in_order` runs 64
  front-end creates of 255-byte names through `Files::batches` while N is frozen.
- Nit 1: `Files::batches` says why an apply error may drop its count.
- Minor 1 (btree.rs), Minor 2 (txn.rs) and Nit 2 (btree.rs) are in files this round does not
  touch.

## Predictions (written before the sitting)

Paired medians, Breenix over Linux, against origin/main in a detached worktree:

- disk.small-files-sync moves down, from about 2.0 to 1.3-1.6. Its sync phase's guest CPU falls
  from about 88 ms to 15-35 ms; create and stat CPU fall by the checkpoint work that no longer
  runs during them (about 10-20 ms together).
- disk.unlink: down or no change (simulator 15% lower per call).
- disk.walk-teardown: no change, with teardown CPU 2-6 ms lower (fix 2 removes about two point
  lookups of the 7 an unlink's replay made).
- disk.create, disk.stat and disk.walk: no change. A create or walk move up would mean the larger
  overlay costs namei, as iteration 86 found at 65,536.
- No row moves up.

## Sitting a: fixes 1 and 2 (head 48ae07fd6)

One hold of the lock, starting 07:25 ET. Before: origin/main 1c2c57941 (detached worktree, its
own `build-breenix`), run `dev323-td4-before-1c2c57941-20261209-a`. After: 48ae07fd6, kernel
staged on the before tree's image and probes (`stage-kernel-only.py`; the diff changes only
kernel, tools and docs paths), run `dev323-td4-after-48ae07fd6-20261209-a`. Each half is one
paired run with its own Linux guest, cases walk and small-files, 6 pairs at round size 4, 24
matched samples per row; both series recorded with `vigil-cli breenix bench record`.

| row | before | after | verdict |
|---|---|---|---|
| disk.small-files-sync | 2.141 [1.954, 2.209] | 1.649 [1.072, 2.020] | no change |
| disk.walk-teardown | 2.343 [2.139, 2.559] | 3.721 [2.110, 4.440] | no change |
| disk.walk | 1.019 [0.991, 1.040] | 1.501 [0.956, 3.437] | no change |
| disk.create | 1.244 [1.157, 1.270] | 1.203 [1.173, 1.240] | no change |
| disk.stat | 1.035 [0.995, 1.076] | 1.049 [0.999, 1.078] | no change |
| disk.unlink | 0.793 [0.789, 0.811] | 0.775 [0.723, 0.802] | no change |

Guest CPU over the 4 vCPUs, median of 24 (ms), and the Breenix wall medians:

| phase | Breenix before | Breenix after | Linux before | Linux after |
|---|---:|---:|---:|---:|
| small-files create | 60.0 | 51.0 | 40.0 | 40.0 |
| small-files stat | 12.0 | 6.0 | 10.0 | 10.0 |
| small-files unlink | 44.0 | 21.5 | 30.0 | 30.0 |
| small-files sync | 80.5 | 36.0 | 0.0 | 0.0 |
| walk teardown | 64.5 | 135.5 | 30.0 | 30.0 |

small-files-sync's Breenix median fell from 165.5 to 112.4 ms (Linux 77.5 both halves), and
each phase's CPU fell as predicted, but its interval widened to [1.072, 2.020] and overlaps, so
by the rule it shows no change. The walk-teardown prediction failed: its Breenix samples split
in two, 10 of 24 at 60.6-73.7 ms (each below the before half's 67.4-85.5) and 14 of 24 at
132.9-144.4 ms, with CPU equal to wall and the teardown's sync at about 18 ms in both modes.

### The slow teardowns

A profile boot of 8 back-to-back walk teardowns (profile kernel at cf9bb4bf1, the same code;
prediction recorded before the boot: the extra time is in the rmdirs' settlement, by a batch
fallback or a frozen checkpoint) caught 5 slow captures (149-157 ms busy) and 3 fast (71-91).
Each slow capture replayed 10,002 creates as 10,002 one-create batches (`dr.cre.op`, about
42 ms with apply) and waited 98-102 ms for the mount lock in `unlinkat` (`re.lock`); the fast
captures replayed 2 and waited 26-28 ms. The prediction's second branch held: the walk fixture's
sync froze its 10,000 creates, and when the teardown's first rmdir settled the front end before
the worker had landed that list in the open view, the foreground applied the 10,000 itself.

The fixture makes its files with an O_CREAT open and no write, which the front end defers as
`Change::Create`; only removals and creates with a write folded in (`Change::Born`) were
replayed as batches. Before fix 1, the request at 8,192 deferred changes froze part of the
fixture before its sync, so that sync froze fewer creates; with fix 1 it freezes the 10,000.

3. **Plain creates replay in leaf batches.** `replay_births` takes `Change::Create` of an empty
   regular file into the run, and `Files::create_batch` makes it with
   `create_node_prepared_edits`, refusing the batch when the tree assigns another inode number.
   Test: `plain_front_end_creates_settle_in_leaf_batches` settles 300 such creates in 16 tree
   walks; on the previous code, 1,204. Simulator, 3 rounds against fixes 1 and 2: walk teardown
   159.6 to 109.1 ms, small-files no change.

## Predictions for sitting b (written before it)

Against origin/main be82db09d, head with fixes 1-3:

- disk.walk-teardown: one mode near the fast samples above; its CPU from about 65 ms (before)
  to 50-65 ms, and the row down or no change. No sample above 100 ms.
- disk.small-files-sync: down, to 1.3-1.7 (as sitting a's medians); its phases' CPU as in
  sitting a's after half.
- disk.create, disk.stat, disk.unlink and disk.walk: no change.
- No row moves up.

## Sitting b: fixes 1-3 (head 5bac4a693)

One hold of the lock, starting 08:01 ET. Before: origin/main be82db09d (detached worktree, its own
`build-breenix`), run `dev323-td4-before-be82db09d-20261209-b`. After: 5bac4a693 (fixes 1-3 and
main be82db09d merged), kernel staged on the before tree's image and probes, run
`dev323-td4-after-5bac4a693-20261209-b`. Each half one paired run with its own Linux guest, cases
walk and small-files, 6 pairs at round size 4, 24 matched samples per row, both series recorded
with `vigil-cli breenix bench record`.

| row | before | after | verdict |
|---|---|---|---|
| disk.small-files-sync | 2.131 [2.057, 2.252] | 1.680 [1.374, 1.872] | moved down |
| disk.walk-teardown | 2.342 [2.141, 2.668] | 2.394 [2.259, 2.670] | no change |
| disk.walk | 1.046 [0.972, 1.109] | 2.908 [2.429, 3.015] | moved up |
| disk.create | 1.214 [1.185, 1.332] | 1.263 [1.169, 1.318] | no change |
| disk.stat | 1.017 [0.969, 1.058] | 1.051 [0.961, 1.099] | no change |
| disk.unlink | 0.810 [0.786, 0.853] | 0.768 [0.726, 0.804] | no change |

Guest CPU over the 4 vCPUs, median of 24 (ms):

| phase | Breenix before | Breenix after | Linux before | Linux after |
|---|---:|---:|---:|---:|
| small-files create | 66.0 | 54.0 | 40.0 | 40.0 |
| small-files stat | 13.0 | 6.0 | 10.0 | 10.0 |
| small-files unlink | 50.0 | 22.0 | 30.0 | 30.0 |
| small-files sync | 89.0 | 39.5 | 0.0 | 0.0 |
| walk populate (not a row) | 117.0 | 62.0 | 40.0 | 40.0 |
| walk | 2.0 | 5.0 | 0.0 | 0.0 |
| walk teardown | 72.0 | 67.0 | 30.0 | 30.0 |

Prediction against result: small-files-sync moved down, to 1.680, inside the predicted 1.3-1.7,
with its phases' CPU as in sitting a. disk.walk-teardown shows no change, as one of the two
predicted outcomes, but the prediction of no sample above 100 ms failed: 2 of 24 were (100.4 and
101.1 ms) and 7 of 24 were 95.7-101.1 ms. The prediction that disk.walk holds failed: it moved up.

The walk and the teardown share one cost. Per sample, the walk took 1.0-1.2 ms in 7 of 24 and
3.1-3.8 ms in 17 of 24; the 7 fast walks are exactly the 7 teardowns of 95.7-101.1 ms. The
teardown's share is the landing that sitting a's profile showed, by code reading: the walk
fixture's sync freezes its 10,000 creates, N+1 records changes while N is frozen, so the worker
replays N+1's record onto N's view without the mount lock (`replay_away`), and until that view
swaps in, the open view is N+1's scratch fork without N's front-end list. A teardown whose first
rmdir settles the front end before the swap applies the frozen list itself
(`front_apply_frozen`), now as batches (fix 3), about 25 ms more. The walk's 2.3 ms is not
attributed: the profile boot captured teardowns only, and this round did not boot again. The
pairing says a sample pays in one place or the other. Before fix 1 the frozen list at the
fixture's sync was smaller, and the walk paid in 0 of 24 samples.

Next step, not in this round: when the worker is replaying away and the frozen list is
unapplied, the foreground settlement duplicates the worker's work on the scratch fork. Waiting
for the swap, or applying the frozen list where it is cheaper, would remove both the walk's and
the teardown's share; it touches the install and replay protocol (design 6.1), so it needs its
own reading of the worker's swap and wake-ups before any change.

## Round c: the walk times the walk (DEV-325(2))

Ruling DEV-325(2): the walk does not cause its fixture's creates, so disk.walk times the walk and
the work the walk causes, with the fixture synced, untimed, before the timed walk on both
systems. The instrument is its own commit (528df3d30, probe version 6), and RIG.md records the
argument under disk.walk.

Deviation from the ruling: the fixture already ended with one untimed sync(2) (`settle` in
`io_work::walk`), so the instrument adds a second. By code reading, one sync does not land the
fixture on Breenix. `finish_publication` wakes N's sync receipts once N is installed. When
N+1 logged records while N was frozen, the worker then replays them onto N's next view
without the mount lock and swaps that view in (`replay_off_lock`). Until the swap, the open
view is N+1's scratch fork, which lacks N's front-end list. The second sync asks for N+1, and
`commit_generation`'s freeze loop finishes a pending replay (`replay_away`) before it freezes
N+1, so the walk starts after the swap. On Linux the second sync follows a sync that already
wrote the fixture.

### Predictions for sitting c (written before it)

Before: origin/main 429506d58 plus the instrument commit alone. After: this branch's head.
Both halves run probe version 6.

- disk.walk: no change, both halves at about 1.0-1.1, with each of the after half's 24 walks
  under 2 ms. Breenix's walk CPU about 2 ms in both halves (sitting b: 5.0 after).
- disk.walk-teardown: down or no change. 0 of the after half's 24 teardowns apply the
  fixture's frozen list, so 0 fall in sitting b's 95-101 ms band, and the after half's teardown
  CPU is at or below the before half's (sitting b: 72 before, 67 after).
- disk.small-files-sync: down, to 1.3-1.8, as in sitting b; the instrument does not touch it.
- disk.create and disk.unlink: no change.
- No row moves up.

### Sitting c (head 2aa4e0828)

One hold of the lock, starting 08:38 ET. Before: origin/main 429506d58 plus the instrument commit
(detached tree, local commit b5086a5e9, its own `build-breenix`), run
`dev325-td4-before-b5086a5e9-20261209-c`. After: 2aa4e0828, kernel staged on the before tree's
image and probes (`stage-kernel-only.py`; the two trees differ only in kernel, tools and docs
paths), run `dev325-td4-after-2aa4e0828-20261209-c`. Each half one paired run with its own Linux
guest, cases walk and small-files, 6 pairs at round size 4, 24 matched samples per row, both
series recorded with `vigil-cli breenix bench record`.

| row | before | after | verdict |
|---|---|---|---|
| disk.small-files-sync | 2.038 [1.904, 2.220] | 1.507 [1.208, 2.019] | no change |
| disk.walk-teardown | 2.454 [2.269, 2.603] | 2.250 [2.061, 2.330] | no change |
| disk.walk | 0.806 [0.741, 0.858] | 0.759 [0.718, 0.761] | no change |
| disk.create | 1.249 [1.166, 1.304] | 1.218 [1.178, 1.251] | no change |
| disk.unlink | 0.767 [0.711, 0.831] | 0.750 [0.719, 0.788] | no change |
| disk.stat (not asked for) | 1.002 [0.947, 1.101] | 1.023 [0.970, 1.084] | no change |

Guest CPU over the 4 vCPUs, median of 24 (ms):

| phase | Breenix before | Breenix after | Linux before | Linux after |
|---|---:|---:|---:|---:|
| small-files create | 66.0 | 50.0 | 40.0 | 40.0 |
| small-files stat | 13.0 | 6.0 | 10.0 | 10.0 |
| small-files unlink | 48.5 | 20.0 | 30.0 | 30.0 |
| small-files sync | 83.0 | 34.0 | 0.0 | 0.0 |
| walk populate (not a row) | 119.5 | 61.5 | 40.0 | 40.0 |
| walk | 1.0 | 1.0 | 0.0 | 0.0 |
| walk teardown | 76.0 | 60.0 | 30.0 | 30.0 |

Prediction against result:

- disk.walk held, as predicted: 24 of 24 after-half walks took 0.8-1.0 ms (before 0.8-1.8), and
  the walk's CPU is 1.0 ms in both halves. With the fixture landed, the walk's paired median is
  below 1 in both halves (Linux's wall medians 1.2 and 1.1 ms).
- disk.walk-teardown: no change, one of the two predicted outcomes. 0 of 24 after-half teardowns
  fell in sitting b's 95-101 ms band (after 60.7-75.0 ms, before 69.1-96.5), and its CPU fell
  from 76.0 to 60.0 ms, as predicted. The intervals overlap by 0.061.
- disk.small-files-sync: the prediction failed. The median, 1.507, lies in the predicted
  1.3-1.8, and each phase's CPU fell as in sittings a and b. But the after half's Breenix
  samples split: 17 of 24 at 80.0-131.0 ms and 7 of 24 at 156.0-195.4 ms. Its interval reaches
  2.019, past the before half's lower bound of 1.904, so by the rule it shows no change. This
  round did not attribute the slow 7; sitting b's after half showed the same row at
  [1.374, 1.872].
- disk.create and disk.unlink: no change, as predicted. No row moved up.

Decision by DEV-325(2): small-files-sync and walk-teardown did not move down, so #3671 stays a
draft.

## Round d: the small-files slow mode (DEV-326(2))

Sitting c's after half split in small-files-sync: 17 of 24 samples at 80.0-131.0 ms and 7 of 24
at 156.0-195.4 ms. Ruling DEV-326(2) asked which phase grows in the slow samples, whether main
shows the same mode, and whether the doubled FRONT_MAX makes an occasional flush larger.

### What the receipts already showed

Sitting c's receipts carry each phase's wall time and guest CPU. In 7 of 7 slow after-half
samples the extra time is in the sync phase: sync 80.1-114.4 ms against 11.3-15.5 ms in the
fastest 7. Create wall is 49.0-52.6 ms (24 of 24: 44.8-58.3 ms), and the slow samples' unlink CPU is 28-45 ms
(fast: 18-20) and their stat CPU 5-12. That is the before half's shape: 22 of its 24 samples have
sync 79.3-107.9 ms, stat CPU 10-15 and unlink CPU 43-56, and the slow after-half totals
(156.0-195.4 ms) lie inside the before half's (134.0-197.4 ms).

### Attribution (profile kernel, one hold of the lock, 09:11 ET)

Main 170619693 merged into this branch first (a1e12f9b0). Two profile boots, main's kernel (the
before tree a00640b1d: main plus the userland-only walk instrument) and then this branch's, each on
the same stamped image. Each boot ran the rig's round shape four times: 3 warm-up and 4 walk
samples, 3 warm-up and 4 small-files samples, then a 2.5 s QMP pause. The 28 small-files runs per kernel were
profiled whole, from the first create through the sync, and each phase
boundary kept the profile kernel's freeze counters, so each freeze is placed in a phase with its
trigger.

| | main | this branch |
|---|---|---|
| captures with a freeze inside the create burst | 28 of 28 | 1 of 28 |
| its trigger | front request at 8,193-8,198 changes (27); a plain request at 6,940 (1) | a plain request at 9,051 (front_request 0, grants_due 0) |
| small-files total, those captures | 166.9-206.1 ms | 210.1 ms |
| sync, those captures | 42.0-85.9 ms | 92.0 ms |
| device writes, those captures | 33.3-40.6 MiB in 503-601 writes | 43.5 MiB in 661 writes |
| other captures | 0 of 28 | 25 mid (sync 29.5-46.9 ms), 2 fast (12.1, 13.4 ms) |

The slow mode is main's mode. A generation freezes part-way through the 10,000 creates. The
unlinks cannot cancel the frozen creates, so the sync replays them and reclaims their orphans
(replay 38.6-54.8 ms and orphan reclaim 11.2-14.7 ms on main, 43.1 and 13.7 on the branch). Main
enters it in 27 of 28 captures through its front request at 8,192. This branch's front request
(16,384) is not reached by a 10,000-file cycle, so it enters only when another request freezes
the open generation during the burst. That request is not FRONT_MAX's: it is a plain commit
request, and main shows the same kind once (its sample 50, at 6,940 changes). Its setter is not
attributed by the instrument. By code reading the leading candidate is the follow-up checkpoint
the worker asks for after an install while DEAD nodes remain (`reap && state.dead_remaining != 0`
in the install path, 16 reaped per checkpoint), which a slow sample's orphan reclaim can extend
into the next sample's burst.

On the flush: the slow capture's freeze took 9,051 changes against main's 8,193-8,198, and it
wrote 43.5 MiB against main's 33.3-40.6 MiB. A freeze from a plain request lands anywhere in the
burst, so the frozen set is bounded by the cycle's 10,000 files, not by FRONT_MAX; main's
front request fixes it at 8,192. A front bound lower than the burst would freeze the cycle at that bound, as main's 8,192 does
(24 of 24 sitting-d before samples), rather than bound it.

The mid mode has no freeze in the cycle, yet its sync moves 13,019-16,096 changes against
10,100-10,221 in the 2 fast captures, including foreground-settled creates and unlinks (`dr.cre`, `dr.unl`)
and orphans. By code reading, a settle of the front end during the cycle (`front_apply_frozen`
via `front_settled`) calls `forget_births`, after which no unlink in that generation cancels its
create. Main's freeze at 8,192 hides this mode. It is the install and replay protocol
NOTES.md already names as the next design item (6.1).

The simulator did not reproduce either mode. Its small-files and walk rows skipped bbench's
untimed settles; with them added (commit 6c245f237), a 3-round sitting at round size 7 gives main
66.7-80.4 ms syncs with the 8,192 freeze's 35.7 MiB written in each of 21 samples, and this branch
10.5-14.1 ms in 21 of 21. Its worker does not run concurrently with the burst, which both rig
modes need.

### Predictions for sitting d (written before it)

- disk.small-files-sync: the after half below 145 ms in at least 16 of 24 samples, the before
  half above 145 ms in at least 20 of 24; the row moves down or shows no change.
- disk.walk-teardown, disk.walk, disk.create, disk.unlink: no change. No row moves up.

### Sitting d (head 6c245f237)

One hold of the lock, 09:17-09:19 ET. Before: main 170619693 plus the walk instrument (detached
tree, local commit a00640b1d, its own `build-breenix`), run `dev326-td4-before-a00640b1d-20261209-d`.
After: 6c245f237, kernel staged on the before tree's image and probes (`stage-kernel-only.py`; the
trees differ only in kernel, tools and docs paths), run `dev326-td4-after-6c245f237-20261209-d`.
Each half one paired run with its own Linux guest, cases walk and small-files, 6 pairs at round
size 4, 24 matched samples per row, both probe version 6, both series recorded with `vigil-cli
breenix bench record`.

| row | before | after | verdict |
|---|---|---|---|
| disk.small-files-sync | 2.173 [1.972, 2.215] | 1.557 [1.340, 2.083] | no change |
| disk.walk-teardown | 2.542 [2.309, 2.687] | 2.247 [2.070, 2.370] | no change |
| disk.walk | 0.752 [0.702, 0.796] | 0.738 [0.703, 0.782] | no change |
| disk.create | 1.221 [1.160, 1.282] | 1.210 [1.169, 1.254] | no change |
| disk.unlink | 0.809 [0.773, 0.850] | 0.752 [0.732, 0.814] | no change |
| disk.stat (not asked for) | 1.062 [0.956, 1.090] | 1.035 [1.010, 1.084] | no change |

Breenix small-files samples, each half's 24:

| | before | after |
|---|---|---|
| total above 145 ms | 24 of 24, 150.9-174.8 ms | 9 of 24, 151.8-188.4 ms |
| total below 145 ms | 0 of 24 | 15 of 24, 82.4-139.1 ms |
| sync phase | 79.1-95.6 ms (24) | 11.5-11.8 (4), 19.1-62.5 (11), 72.3-113.9 (9) |
| stat CPU 10 ms or more and unlink CPU 40 ms or more (in-burst freeze shape) | 24 of 24 | 6 of 24 |

Prediction against result: no row moved in either direction, as predicted. The before half was
above 145 ms in 24 of 24, as predicted; the after half was below it in 15 of 24, short of the
predicted 16. Two after-half samples (187.7 and 188.4 ms, sync 113.9 and 111.1 ms) exceed the
before half's slowest (174.8 ms, sync 95.6 ms), as a freeze later in the burst than 8,192 predicts.

Decision by DEV-326(2): the slow mode predates #3671 (main is in it in 24 of 24 sitting-d samples
and 28 of 28 profile captures), and no row moved up, so #3671 is marked ready. Neither residual
trigger (the plain request in the burst, the settle that forgets births) is introduced by this
branch; both are recorded for design item 6.1.

## Gate and checks

Round d (code state 6c245f237: main 170619693 merged, the simulator's rows changed, no kernel or
host-test change of this branch since 0b8ba8a88):

- `breenfs-sim crash --set full`: 11,113 checks, 0 failures. The simulator builds without
  warnings; the crate has no unit tests, and its changed rows ran in the sittings above.
- The aarch64 profile kernels of main (a00640b1d) and of a1e12f9b0, the staged release kernel and
  the boot_tests kernel built with no warning.
- ARM64 service-sequence gate, one boot on the max profile at 6c245f237: structure preflight
  110/110, BOOT_TEST_FAIL 0, gate passed. Its image build first refused the tree, because the
  kernel-only staging had copied in the before tree's libc.a; `userspace/programs/build.sh --arch
  aarch64` rebuilt it.

Round c (code state 0b8ba8a88, the same code as head 2aa4e0828):

- Default runs: vfs-host-tests 756 passed; breenfs-host-tests 424 in its library and its
  integration tests passed; tools/breenfs and breenfs-sim passed. The reworked long-name test
  ran once at its final content: `LONG_NAME_BATCH prefill=6 creates=64 mkdir_walks=17 halvings=1`.
- The x86-64, aarch64 and aarch64 profile kernels add no warning; breenfs-host-tests prints the
  same single `OpenCache` warning as before.
- `breenfs-sim crash --set full` was not run again: round c changes kernel source only under
  `cfg(test)` and in one comment, so the crash set's code is that of 5bac4a693.
- ARM64 service-sequence gate, one boot on
  the max profile at 2aa4e0828: structure preflight 110/110, BOOT_TEST_FAIL 0, gate passed.

Earlier rounds:

- ARM64 service-sequence gate, one boot on the max profile at 5bac4a693: structure preflight
  110/110, BOOT_TEST_FAIL 0, gate passed.
- Default runs at 1661e31c5 (the code of 5bac4a693): vfs-host-tests 756 passed; breenfs-host-tests
  424 in its library and its integration tests passed; tools/breenfs and breenfs-sim passed.
- The x86-64, aarch64 and aarch64 profile kernels add no warning. breenfs-host-tests prints one
  warning (three `OpenCache` variants unused) from kernel/src/fs/vfs/path_cache.rs, which this
  round does not touch.
- `breenfs-sim crash --set full`: 11,113 checks, 0 failures, after fix 1, after fix 2 and the
  Minors, and after fix 3.
