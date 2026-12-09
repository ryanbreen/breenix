# BreenFS v2 rig check 7 (DEV-309(4))

Rig check 6 (`rig-check-6.md`) removed create's tail: after fix 4, no create in 40 was above
15 us. Its after half still had a middle group of creates at 6.8-15 us per file (10 of 40, and
5 of 40 in the before half), with no checkpoint write during the sample. That group now sets
create's median. This check attributes the group, fixes its largest cause, and measures the fix
with 5 pairs.

## What rig check 6's receipts already show

The production receipts of rig check 6's sitting d (`heap7.py`, `stat7.py` over its after half)
split the samples by the kernel heap:

- **Fast samples** (median 5.10 us per create, 20 of 40) start with the heap 40-90 MB below its
  later level, and the heap grows 25-90 MB during the sample.
- **Middle samples** (median 6.82 us, range 5.17-8.38) start at the heap's high level, about
  1,780-1,800 MB free against 1,832-1,873 MB, and the heap grows less than 3 MB during the
  sample. Samples 28-32 hold the heap flat for five samples in a row, and 5 of those 5 are in the
  middle group (6.98-8.38 us).
- stat (0.61-0.81 us) and unlink (2.0-2.4 us outside checkpoint samples) do not change between
  the groups. Per sample, the medians are 277 and 308 context switches, 60 and 74 reschedule
  SGIs, and 50,512 and 50,520 syscalls.

A flat heap over a sample is what code reading predicts when no checkpoint freezes during the
sample's creates. The front end's unlinks then cancel the creates their births still hold
(design 7.2), and those files' pages and inodes go with them. In the fast samples a freeze
ends the births, so the unlinks leave orphans whose memory stays until a checkpoint. No freeze
during the creates means a generation was still publishing while they ran, or the worker was not
asked for one. The receipts cannot say which, or where the create's time went. Rig check 6's
profile-feature sitting (c) did not reach the flat state: its heap grew 14-53 MB in each of its 19
samples without a device write, and its creates outside the tail were 6.5-9.3 us.

## Attribution sitting: instrument

Deviation from the brief, in one sentence: since rig check 6's profile-feature kernel added
about 45% to a create and did not form the flat-heap state, the sitting runs two scratch kernels
in one hold of the lock, the production kernel with cheap counters (run A) and the
profile-feature kernel with the same counters (run B). Both are scratch builds in detached
worktrees and are not pushed. Each run uses rig check 6's paired flow (5 pairs, round size 8,
`fsync,small-files`), and records no series.

The counters (`attr7_*` lines of `/proc/breenix/fs-mutation-costs`) are:

- each openat, write, close, newfstatat, unlinkat and mkdirat syscall's count and time;
- the front-end create's stages, each timed: the mount-lock wait, the checks, the grant, the
  overlay and deferred-list update, and the open-file finish;
- at each front-end create, whether a frozen generation is pending, has a frozen front list or
  is replaying, and the sizes of the overlay, the deferred list, the priced node set, the replay
  log and the journal buffer;
- the front end's own counters (creates, cancellations, waits for a full list, declines by
  cause);
- on run B, the per-CPU tallies of allocations, lock acquisitions, IRQ masks and preemption.

bbench reads that file, `/proc/stat`, `/proc/meminfo` and `/proc/interrupts` at the create
phase's start and end, so each delta covers the timed creates only (`ana7.py`).

## Attribution sitting: prediction (written before it)

- Run A forms the middle group: at least 5 of 40 samples at 6.8-15 us per create.
- In the middle group a frozen generation is pending for at least 80% of the front-end creates;
  in the fast samples, for at most 50%.
- In the middle group the deferred list is longer, and fewer than 10% of the front creates
  wait for a full list (`full`).
- Most of the middle group's excess per create (at least 60%) is inside the filesystem's
  create stages (checks, grant, overlay and deferred-list update, finish). The mount-lock wait
  takes less than 20%, and context switches and interrupts per file do not change by more than
  20%.
- Run B does not form the flat-heap state, as in rig check 6's sitting c.

## Attribution sitting: results

Sitting a, 18:23-18:25 ET, one hold of `breenix-bench-sitting`, started at a 1-minute load of
8.73. Run A is `rc7-attr-headrig-ff10de2-20261208-a` (main 4c77d6343 with the counters), run B
is `rc7-attr-base-602cd61-20261208-a` (the same on the profile-feature kernel). 40 small-files
samples each (`ana7.py`, `full7.py`).

**Run A.** 23 of 40 samples at or below 6.8 us per create, 16 at 6.8-15 us and 1 at 17.2 us.
Each sample either has two waits for a full front-end list during its creates or has none.
20 of 40 have the two waits, and their creates are 5.99-9.38 us (median 7.52) outside sample
13 (17.19 us). The other 20 have none, at 5.00-5.98 us (median 5.57). Over the create phase, per
file, fast samples against the middle group:

| Part of a create (ns per file) | Fast (23) | Middle (16) | Share of the 1,950 ns excess |
|---|---|---|---|
| create's `wait` span (here the full-list wait) | 188 | 2,163 | 101% |
| mount-lock wait (`stage.lock`) | 174 | 55 | -6% |
| checks, grant, overlay and list update, open-file finish (`stage.*`) | 2,081 | 2,142 | 3% |
| write syscall | 1,872 | 1,843 | -1% |
| close syscall | 227 | 235 | 0% |
| openat syscall, whole | 3,131 | 5,176 | 105% |

| State at each front-end create (mean) | Fast | Middle |
|---|---|---|
| a frozen generation pending | 0.59 | 0.18 |
| N+1's replay onto installed N in progress | 0.32 | 0.82 |
| deferred list length | 5,163 | 7,038 |
| full-list waits per file | 0 | 0.0002 (2 a sample) |
| context switches per file | 0.019 | 0.024 |

The full-list wait holds 101% of the middle group's excess. Admission, the overlay and list
update, the path cache (inside the finish stage), page allocation (inside the write) and lock
waits hold 3%, -1% and -6% of it (table). The scheduler's switches rise by 0.005 per file: 50
switches over a sample's 10,000 creates, about the waits' own sleeps and wakes. The sequence,
the same in each of the 20 samples: N is still frozen for the first 18% of the creates, N
installs, and N+1's replay onto N's view runs for the rest of the sample. A freeze waits for
that replay (`commit_generation_attempt`: a replaying mount takes a share and does not
freeze). A file's create and its write's inode edit are two deferred changes, so the list
reaches FRONT_MAX (16,384) at file 8,192. Each create after that waits for a freeze, which
cannot come before the replay ends: 4-37 ms of wait a sample.

**Run B.** The profile-feature kernel forms the same group: 20 of 40 samples have the two
full-list waits, at 6.73-9.48 us (median 8.30), against 6.06-10.08 (median 7.10) without them.
Its own wait-site instrument puts `create.wait-front-full` at 1,170 ns per file of the middle
group's 1,256 ns excess (93%).

### Prediction errors

| Prediction | Result |
|---|---|
| Run A forms the group, at least 5 of 40 at 6.8-15 us | right: 16 of 40 |
| A frozen generation pending for at least 80% of the middle group's creates, at most 50% of the fast ones' | wrong: 18% and 59%; what blocks the freeze in the middle group is N+1's replay (82%) |
| A longer list, under 10% of creates waiting for a full list | right: 7,038 against 5,163; 2 creates in 10,000 wait |
| At least 60% of the excess inside the create's stages; lock wait under 20%; switches and interrupts within 20% | wrong on the first and third: the stages hold 3% and the full-list wait 101%; lock wait -6%; switches and interrupts rise 24% and 25% |
| Run B does not form the flat-heap state | wrong: 22 of its 40 samples grow the heap by 20 MB or less |

## Fix 6

e068f2fd4. An inode edit of a file whose create the open generation's deferred list still
holds, with no edit of the file deferred after the create, rewrites that create as
`Change::Born` (design 7.3), which applies the create storing the edited inode
(`ops::create_born`). The journal still takes the edit's own record, so recovery replays create
and edit as before. A cancelling unlink takes a `Born` as it takes a `Create`. A file's create,
write and close are then one deferred change, and a sample's 10,000 files stay below FRONT_MAX
while N+1's replay holds off the freeze.

- Host test `a_written_files_inode_edit_is_folded_into_its_deferred_create`: three created and
  written files leave three deferred changes, the unlink of one cancels its folded create, and
  the checkpoint stores the inode the overlay showed for each of the other two. With folding
  off it fails at the first check (six changes for three files).
- The simulator's `full` at e068f2fd4: crash full 0 failed of 11,113 checks, faults 0 failed,
  and ENOSPC 1 failed: `front-cancel`'s case of a create, eight appends and an unlink expected
  no cancellation, since the eight inode edits passed a birth's six. With fix 6 they fold into
  the create, so the unlink cancels it, which is the fix's intent. The case now expects 1
  cancellation (design 7.3), and ENOSPC is 0 failed. Host tests: 516 and 736 passed, 0 failed;
  six kernel builds (x86-64 and ARM64; production, testing, profile) with 0 warnings; stack
  budgets pass.

## Paired sitting: prediction (written before it)

One sitting under the lock, rig check 6's paired flow: 5 pairs, round size 8,
`fsync,small-files`. The before half is origin/main in a detached worktree, the after half is
this branch's head; each half has its own Linux run. Rows are quoted as the rig's paired median
and its 95% two-level bootstrap interval; a row moved only if the intervals do not overlap.

- **disk.create.** Before half: 5-20 of 40 small-files samples at 6.8-15 us per create, paired
  median 1.30-1.45. After half: at most 3 of 40 at 6.8-15 us and 0 above 15 us (no sample's
  creates reach FRONT_MAX), paired median 1.18-1.30. The intervals separate: create moves down.
- **disk.unlink.** A cancelling unlink of a `Born` costs what one of a `Create` costs: no change.
- **disk.stat.** No change.
- **disk.fsync.** No change.
- No row moves up.

## Paired sitting: results

Sitting p, 18:55-18:57 ET, one hold of `breenix-bench-sitting`, started at a 1-minute load of
8.85 (6.13 at its end). Before: origin/main d0926f0a8, series `bfs2-rc7-base-d0926f0-20261208-p`.
After: a9953a6c0 (the kernel of e068f2fd4), series `bfs2-rc7-head-a9953a6-20261208-p`. Each half
ran its own Linux guest, 5 pairs, round size 8, `fsync,small-files`, 40 samples per row; each
series is recorded with `vigil-cli breenix bench record` (4 of 4 recorded). Rows are the rig's
paired median and its 95% two-level bootstrap interval (`paired_boot.py`).

| Row | Before: paired median [95%] | After: paired median [95%] | Verdict |
|---|---|---|---|
| disk.create | 1.869 [1.526, 1.964] | 1.379 [1.275, 1.428] | moved down (intervals separate) |
| disk.unlink | 0.848 [0.811, 0.887] | 0.857 [0.824, 0.898] | no change (intervals overlap) |
| disk.stat | 1.064 [1.005, 1.096] | 1.119 [1.057, 1.158] | no change (intervals overlap) |
| disk.fsync | 0.163 [0.140, 0.355] | 0.267 [0.141, 0.352] | no change (intervals overlap) |

Medians over the 40 samples, before and after: Breenix create 0.07557 and 0.05754 s per 10,000
files, Linux create 0.04188 and 0.0418 s; Breenix unlink 0.02507 and 0.02511 s, stat 0.006301
and 0.006602 s, fsync 0.106 and 0.1127 ms. Per sample (`receipts.py`, `tailcount6.py`), creates
at or below 6.8 us, 6.8-15 us and above 15 us per file:

| Half | at or below 6.8 | 6.8-15 | above 15 | create median, slowest (us per file) |
|---|---|---|---|---|
| before | 15 | 25 | 0 | 7.56, 9.27 |
| after | 40 | 0 | 0 | 5.75, 6.63 |

24 of the before half's 25 middle samples had no device write during the sample (sample 19 had
171). Unlink samples above 5 us: 7 of 40 before, 0 of 40 after.

| Prediction | Result | Verdict | Right? |
|---|---|---|---|
| disk.create before: 5-20 of 40 at 6.8-15 us, paired median 1.30-1.45 | 25 of 40, 1.869 | moved down | wrong: 25, against 5 and 10 in rig check 6's halves and 16 in run A |
| disk.create after: at most 3 of 40 at 6.8-15 us, 0 above 15, paired median 1.18-1.30; intervals separate | 0 of 40 and 0, 1.379; intervals separate | moved down | right on the counts and the separation, wrong on the median (1.379 is above 1.30) |
| disk.unlink no change | 0.848 -> 0.857 | no change | right |
| disk.stat no change | 1.064 -> 1.119 | no change | right |
| disk.fsync no change | 0.163 -> 0.267 | no change | right |
| No row moves up | no row's intervals separate upward | - | right |

## Decision

Create moved down and no row moved up, so the PR is ready for review (DEV-309(2): the fix lands
with an independent review). What is left of create's ratio is the fast samples' own cost:
5.75 us per file against Linux's 4.18, inside the create's stages (2,081 ns per file in run A)
and the write (1,872 ns).
